package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"syscall"
)

const historyLimit = 512 * 1024
const retainedHistoryLimit = 128

type directoryIdentity struct {
	Device uint64
	Inode  uint64
}

func identity(info os.FileInfo) directoryIdentity {
	stat := info.Sys().(*syscall.Stat_t)
	return directoryIdentity{uint64(stat.Dev), stat.Ino}
}

type installation struct {
	Name, Version, Receipt string
	Directory              directoryIdentity
	Legacy                 bool
}

type pendingActivation struct {
	Previous string
	Next     installation
}

type installationHistory struct {
	Environment, Agent string
	Home               directoryIdentity
	Entries            []installation
	Pending            *pendingActivation
	Removal            *pendingRemoval
}

// The second result tells the locked updater to persist recovery. Storage
// reviews use the same recovered identities without writing to the journal.
func (u updater) readHistory(file string) (installationHistory, bool, error) {
	info, err := u.home.Stat(".")
	if err != nil {
		return installationHistory{}, false, err
	}
	empty := installationHistory{Environment: u.environment, Agent: u.agent, Home: identity(info)}
	body, err := readPrivate(file, historyLimit)
	if errors.Is(err, os.ErrNotExist) {
		return empty, false, nil
	}
	if err != nil {
		return empty, false, err
	}
	var history installationHistory
	if json.Unmarshal(body, &history) != nil || history.Environment != empty.Environment ||
		history.Agent != empty.Agent || history.Home.Inode != empty.Home.Inode ||
		history.Home.Device == 0 || len(history.Entries) > retainedHistoryLimit {
		return empty, false, errors.New("The verified installation history belongs to a different home or is invalid.")
	}
	switch {
	case history.Home.Device != empty.Home.Device:
		err = u.recoverRemount(&history, empty.Home.Device)
	case history.Pending != nil:
		err = u.reconcileActivation(&history)
	default:
		return history, false, nil
	}
	if err != nil {
		return empty, false, err
	}
	return history, true, nil
}

// macOS can assign a new device number after a restart. Translate only
// identities from the original device. Never substitute a new inode.
func (u updater) recoverRemount(history *installationHistory, device uint64) error {
	entries := history.recordedInstallations()
	for _, entry := range entries {
		if entry.Directory.Device != history.Home.Device {
			return errors.New("The installation history spans different devices.")
		}
	}
	for _, entry := range entries {
		entry.Directory.Device = device
	}
	history.Home.Device = device
	if err := u.reconcileActivation(history); err != nil {
		return err
	}
	return u.verifyRemount(*history)
}

func (history *installationHistory) recordedInstallations() []*installation {
	var entries []*installation
	for index := range history.Entries {
		entries = append(entries, &history.Entries[index])
	}
	if history.Pending != nil {
		entries = append(entries, &history.Pending.Next)
	}
	if history.Removal != nil {
		entries = append(entries, &history.Removal.Entry)
	}
	return entries
}

func (u updater) verifyRemount(history installationHistory) error {
	count := len(history.Entries)
	if count == 0 && history.Removal == nil {
		return nil
	}
	active, err := u.linkTarget()
	if err != nil || count == 0 || active != history.Entries[count-1].Name {
		return errors.New("The active installation does not match the remounted guest home.")
	}
	dir, err := u.verifyRecorded(u.home, history.Entries[count-1])
	if err != nil {
		return err
	}
	return dir.Close()
}

func readPrivate(file string, limit int64) ([]byte, error) {
	f, err := os.OpenFile(file, os.O_RDONLY|syscall.O_NONBLOCK|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Size() > limit {
		return nil, errors.New("The verified installation record is not a bounded regular file.")
	}
	stat := info.Sys().(*syscall.Stat_t)
	if int(stat.Uid) != os.Geteuid() || stat.Nlink != 1 || info.Mode().Perm()&0077 != 0 {
		return nil, errors.New("The verified installation record is not private.")
	}
	body, err := io.ReadAll(io.LimitReader(f, limit+1))
	if err != nil || int64(len(body)) > limit {
		return nil, errors.New("The verified installation record exceeds its read limit.")
	}
	return body, nil
}

func saveHistory(file string, history installationHistory) error {
	if err := atomicJSON(file, history); err != nil {
		return err
	}
	return syncDirectory(filepath.Dir(file))
}

func syncDirectory(path string) error {
	dir, err := os.Open(path)
	if err != nil {
		return err
	}
	return errors.Join(dir.Sync(), dir.Close())
}

func (u updater) linkTarget() (string, error) {
	target, err := u.home.Readlink(u.link())
	if errors.Is(err, os.ErrNotExist) {
		return "", nil
	}
	return target, err
}

func (u updater) activationRecord(name, version string, files manifest, legacy bool) (installation, error) {
	info, err := u.home.Lstat(name)
	if err != nil || !info.IsDir() {
		return installation{}, errors.New("The verified installation directory changed.")
	}
	return installation{name, version, receiptDigest(files), identity(info), legacy}, nil
}

func receiptDigest(files manifest) string {
	data, _ := json.Marshal(files) // A map of string keys and fileRecord values.
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

func (u updater) activateVerified(file string, history *installationHistory, name, version string, files manifest, legacy bool) error {
	previous, err := u.linkTarget()
	if err != nil {
		return err
	}
	next, err := u.activationRecord(name, version, files, legacy)
	if err != nil {
		return err
	}
	// Prior history no longer establishes activation order after a manual link
	// change. Preserve every directory and begin a new verified sequence.
	if count := len(history.Entries); count != 0 && history.Entries[count-1].Name != previous {
		history.Entries = nil
	}
	history.Pending = &pendingActivation{Previous: previous, Next: next}
	if err := saveHistory(file, *history); err != nil {
		return err
	}
	if prior, err := u.linkTarget(); err != nil || prior != previous {
		return errors.New("The active installation changed during activation.")
	}
	if err := u.activate(name); err != nil {
		return err
	}
	if err := syncDirectory(u.home.Name()); err != nil {
		return err
	}
	if err := u.reconcileActivation(history); err != nil {
		return err
	}
	return saveHistory(file, *history)
}

func (u updater) reconcileActivation(history *installationHistory) error {
	pending := history.Pending
	if pending == nil {
		return nil
	}
	active, err := u.linkTarget()
	if err != nil {
		return err
	}
	if active == pending.Previous {
		history.Pending = nil
		return nil
	}
	if active != pending.Next.Name {
		return errors.New("The active link changed during an interrupted installation.")
	}
	next := pending.Next
	verified, err := u.verifyRecorded(u.home, next)
	if err != nil {
		return err
	}
	verified.Close()
	history.Entries = append(history.Entries, next)
	if count := len(history.Entries); count > retainedHistoryLimit {
		history.Entries = history.Entries[count-retainedHistoryLimit:]
	}
	history.Pending = nil
	return nil
}

func (u updater) verifyRecorded(parent *os.Root, entry installation) (*os.Root, error) {
	if entry.Name == "." || filepath.Base(entry.Name) != entry.Name || !stableVersion.MatchString(entry.Version) {
		return nil, errors.New("The installation history contains an invalid target.")
	}
	dir, err := openRecorded(parent, entry.Name, entry.Directory)
	if err != nil {
		return nil, err
	}
	files, err := u.recordedManifest(entry, dir)
	if err == nil {
		err = verifyTree(dir, files)
	}
	if err != nil {
		dir.Close()
		return nil, err
	}
	return dir, nil
}

func openRecorded(parent *os.Root, name string, expected directoryIdentity) (*os.Root, error) {
	info, err := parent.Lstat(name)
	if err != nil || !info.IsDir() || identity(info) != expected {
		return nil, errors.New("The verified installation directory is missing or was replaced.")
	}
	dir, err := parent.OpenRoot(name)
	if err != nil {
		return nil, err
	}
	actual, err := dir.Stat(".")
	if err != nil || !os.SameFile(info, actual) {
		dir.Close()
		return nil, errors.New("The verified installation changed while opening it.")
	}
	return dir, nil
}

func (u updater) recordedManifest(entry installation, dir *os.Root) (manifest, error) {
	var files manifest
	var err error
	if entry.Legacy && entry.Name == u.legacyName(entry.Version) {
		files, err = u.legacyFiles(entry.Version, dir)
	} else if !entry.Legacy && u.validInstallationName(entry) {
		files, err = receipt(u.packageDir(entry.Version))
	} else {
		return nil, errors.New("The verified installation name is invalid.")
	}
	if err != nil || receiptDigest(files) != entry.Receipt {
		return nil, errors.New("The verified installation receipt is missing or changed.")
	}
	return files, nil
}

func (u updater) validInstallationName(entry installation) bool {
	prefix := ".tugboat-" + u.agent + "-" + entry.Version + "-"
	suffix, ok := strings.CutPrefix(entry.Name, prefix)
	nonce, err := hex.DecodeString(suffix)
	return stableVersion.MatchString(entry.Version) && ok && err == nil && len(nonce) == 12
}
