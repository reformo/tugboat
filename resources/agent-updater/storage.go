package main

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
)

const installationScanLimit = 2048
const cleanupBatchLimit = 16

type pendingRemoval struct {
	Entry      installation
	Quarantine string
}

type cleanupItem struct {
	Name    string `json:"name"`
	Version string `json:"version,omitempty"`
	Reason  string `json:"reason"`
	Bytes   uint64 `json:"allocatedBytes"`
}

type cleanupReview struct {
	Fingerprint string        `json:"fingerprint"`
	Candidates  []cleanupItem `json:"candidates"`
	Protected   []cleanupItem `json:"protected"`
}

type cleanupResult struct {
	Removed []cleanupItem `json:"removed"`
	Skipped []cleanupItem `json:"skipped"`
}

func privateDirectory(path string) error {
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil || resolved != path {
		return errors.New("The installation storage path is unavailable or redirected.")
	}
	info, err := os.Lstat(path)
	if err != nil || !info.IsDir() || info.Mode().Perm()&0077 != 0 ||
		int(info.Sys().(*syscall.Stat_t).Uid) != os.Geteuid() {
		return errors.New("The installation storage directory is not private.")
	}
	return nil
}

func storageLock(file string) (*os.File, error) {
	f, err := os.OpenFile(file, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, err
	}
	info, err := f.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Mode().Perm()&0077 != 0 ||
		int(info.Sys().(*syscall.Stat_t).Uid) != os.Geteuid() || info.Sys().(*syscall.Stat_t).Nlink != 1 {
		f.Close()
		return nil, errors.New("The agent update lock is not private.")
	}
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		f.Close()
		return nil, errors.New("An agent update is in progress. Wait and review again.")
	}
	return f, nil
}

func runInstallationStorage(args []string) error {
	apply := args[0] == "storage-apply"
	if (apply && len(args) != 6) || (!apply && len(args) != 5) ||
		(args[1] != "codex" && args[1] != "claude") || !environmentID.MatchString(args[4]) {
		return errors.New("Invalid installation storage request.")
	}
	homePath, cache := args[3], args[2]
	state := filepath.Dir(filepath.Dir(homePath))
	if !filepath.IsAbs(homePath) || filepath.Dir(homePath) != filepath.Join(state, "tugboat-project-homes") ||
		cache != filepath.Join(state, "agent-packages") || !strings.HasPrefix(filepath.Base(homePath), args[4]+"-") {
		return errors.New("Invalid project installation scope.")
	}
	if err := privateDirectory(homePath); err != nil {
		return err
	}
	home, err := os.OpenRoot(homePath)
	if err != nil {
		return err
	}
	defer home.Close()
	u := updater{agent: args[1], cache: cache, home: home, environment: args[4]}
	statePath := filepath.Join(cache, "projects", filepath.Base(homePath))
	file := filepath.Join(statePath, u.agent+".json.installations")
	var lease *os.File
	if _, err := os.Lstat(file); err == nil {
		for _, directory := range []string{cache, filepath.Join(cache, "projects"), statePath} {
			if err := privateDirectory(directory); err != nil {
				return err
			}
		}
		lease, err = storageLock(strings.TrimSuffix(file, ".installations") + ".lock")
		if err != nil {
			return err
		}
		defer lease.Close()
	} else if !errors.Is(err, os.ErrNotExist) {
		return errors.New("Could not verify the installation history file.")
	}
	if apply {
		store, err := inheritedStoreLease()
		if err != nil {
			return err
		}
		defer store.Close()
		if lease == nil {
			return errors.New("The verified installation history disappeared.")
		}
		result, err := u.applyCleanup(file, args[5], (*os.Root).RemoveAll)
		if err != nil {
			return err
		}
		return json.NewEncoder(os.Stdout).Encode(result)
	}
	review, _, err := u.reviewCleanup(file)
	if err != nil {
		return err
	}
	return json.NewEncoder(os.Stdout).Encode(review)
}

func inheritedStoreLease() (*os.File, error) {
	descriptor, err := strconv.Atoi(os.Getenv("TUGBOAT_HULL_LEASE_FD"))
	if err != nil || descriptor < 3 {
		return nil, errors.New("Installation cleanup requires Tugboat's verified storage lease.")
	}
	file := os.NewFile(uintptr(descriptor), "Hull store lease")
	if file == nil {
		return nil, errors.New("The verified storage lease is unavailable.")
	}
	info, err := file.Stat()
	home, homeError := os.UserHomeDir()
	expected, pathError := os.Lstat(filepath.Join(home, ".hull"))
	if err != nil || homeError != nil || pathError != nil || !expected.IsDir() ||
		!os.SameFile(info, expected) || syscall.Flock(descriptor, syscall.LOCK_EX|syscall.LOCK_NB) != nil {
		file.Close()
		return nil, errors.New("The verified storage lease does not match the current Hull store.")
	}
	return file, nil
}

func cleanupLink(home *os.Root, agent string) (string, directoryIdentity, error) {
	link := ".tugboat-active-" + agent
	info, err := home.Lstat(link)
	if errors.Is(err, os.ErrNotExist) {
		return "", directoryIdentity{}, nil
	}
	if err != nil || info.Mode()&os.ModeSymlink == 0 {
		return "", directoryIdentity{}, errors.New("The active agent link cannot be verified.")
	}
	target, err := home.Readlink(link)
	if err != nil || target == "." || target == ".." || filepath.Base(target) != target {
		return "", directoryIdentity{}, errors.New("The active agent link points outside its verified scope.")
	}
	return target, identity(info), nil
}

func (u updater) reviewCleanup(file string) (cleanupReview, installationHistory, error) {
	review := cleanupReview{Candidates: []cleanupItem{}, Protected: []cleanupItem{}}
	history, err := u.readHistory(file)
	if err != nil {
		return review, history, err
	}
	if history.Pending != nil {
		// Read-only recovery. The updater commits this same transition on the
		// next startup, or an approved cleanup commits it before mutating.
		if err := u.reconcileActivation(&history); err != nil {
			return review, history, err
		}
	}
	if err := u.reconcileRemoval(file, &history, &review); err != nil {
		return review, history, err
	}
	current, currentLink, err := cleanupLink(u.home, u.agent)
	if err != nil {
		return review, history, err
	}
	otherAgent := "claude"
	if u.agent == "claude" {
		otherAgent = "codex"
	}
	other, otherLink, err := cleanupLink(u.home, otherAgent)
	if err != nil {
		return review, history, err
	}
	retentionVerified := u.retention(history.Entries, current)
	known := make(map[string]bool)
	for index, entry := range history.Entries {
		item := cleanupItem{Name: entry.Name, Version: entry.Version}
		if known[entry.Name] {
			return review, history, errors.New("The installation history contains duplicate targets.")
		}
		known[entry.Name] = true
		switch {
		case index == len(history.Entries)-1:
			item.Reason = "Latest verified activation"
		case index == len(history.Entries)-2:
			item.Reason = "Previous verified activation"
		case entry.Legacy || entry.Name == other || entry.Name == current:
			item.Reason = "Required by an agent or a pinned installation"
		case !retentionVerified:
			item.Reason = "The active or previous installation could not be verified"
		case len(review.Candidates) >= cleanupBatchLimit:
			item.Reason = "Review limit reached"
		default:
			u.classifyCandidate(&review, history.Removal, file, entry, item)
			continue
		}
		review.Protected = append(review.Protected, item)
	}
	if err := u.includeUnknown(&review, known); err != nil {
		return review, history, err
	}
	if pending := history.Removal; pending != nil {
		for _, candidate := range review.Candidates {
			if candidate.Name == pending.Entry.Name {
				review.Candidates = []cleanupItem{candidate}
				break
			}
		}
		if len(review.Candidates) != 1 || review.Candidates[0].Name != pending.Entry.Name {
			review.Candidates = nil
			review.Protected = append(review.Protected, cleanupItem{
				Name: pending.Entry.Name, Version: pending.Entry.Version,
				Reason: "Interrupted removal requires recovery",
			})
		}
	}
	data, err := json.Marshal([]any{history, current, currentLink, other, otherLink, review.Candidates})
	if err != nil {
		return review, history, err
	}
	sum := sha256.Sum256(data)
	review.Fingerprint = hex.EncodeToString(sum[:])
	return review, history, nil
}

func (u updater) retention(entries []installation, current string) bool {
	if len(entries) < 2 || entries[len(entries)-1].Name != current {
		return false
	}
	for _, entry := range entries[len(entries)-2:] {
		dir, err := u.verifyRecorded(u.home, entry)
		if err != nil {
			return false
		}
		dir.Close()
	}
	return true
}

func (u updater) classifyCandidate(review *cleanupReview, pending *pendingRemoval, file string, entry installation, item cleanupItem) {
	root, path := u.home, entry.Name
	if pending != nil && pending.Entry == entry {
		parent, name, err := u.quarantined(file, *pending)
		if err != nil {
			item.Reason = "Interrupted removal requires recovery"
			review.Protected = append(review.Protected, item)
			return
		}
		if parent != nil {
			defer parent.Close()
			root, path = parent, name
		}
	}
	dir, err := openRecorded(root, path, entry.Directory)
	if err == nil {
		defer dir.Close()
		item.Bytes, err = u.removableTree(dir, entry)
	}
	if err != nil {
		item.Reason = "Directory, permissions or verified receipt changed"
		review.Protected = append(review.Protected, item)
		return
	}
	item.Reason = "Older verified activation"
	review.Candidates = append(review.Candidates, item)
}

func (u updater) removableTree(dir *os.Root, entry installation) (uint64, error) {
	if entry.Legacy {
		return 0, errors.New("The pinned installation is protected.")
	}
	files, err := u.recordedManifest(entry, dir)
	if err != nil {
		return 0, err
	}
	return verifiedTree(dir, files, &entry.Directory.Device)
}

func (u updater) reconcileRemoval(file string, history *installationHistory, review *cleanupReview) error {
	pending := history.Removal
	if pending == nil {
		return nil
	}
	quarantine, _, err := u.quarantined(file, *pending)
	if err != nil {
		return err
	}
	if quarantine != nil {
		quarantine.Close()
		return nil
	}
	_, err = u.home.Lstat(pending.Entry.Name)
	if errors.Is(err, os.ErrNotExist) {
		finishRemoval(history, pending.Entry)
		review.Protected = append(review.Protected, cleanupItem{
			Name: pending.Entry.Name, Version: pending.Entry.Version,
			Reason: "Previous removal completed",
		})
		return nil
	}
	return err
}

func (u updater) quarantined(file string, pending pendingRemoval) (*os.Root, string, error) {
	suffix, ok := strings.CutPrefix(pending.Quarantine, ".removing-")
	nonce, err := hex.DecodeString(suffix)
	if !ok || err != nil || len(nonce) != 12 || !u.validInstallationName(pending.Entry) {
		return nil, "", errors.New("The interrupted removal checkpoint is invalid.")
	}
	path := filepath.Dir(file)
	if err := privateDirectory(path); err != nil {
		return nil, "", err
	}
	quarantine, err := os.OpenRoot(path)
	if err != nil {
		return nil, "", err
	}
	info, err := quarantine.Lstat(pending.Quarantine)
	if errors.Is(err, os.ErrNotExist) {
		quarantine.Close()
		return nil, "", nil
	}
	_, original := u.home.Lstat(pending.Entry.Name)
	if err != nil || !info.IsDir() || identity(info) != pending.Entry.Directory || !errors.Is(original, os.ErrNotExist) {
		quarantine.Close()
		return nil, "", errors.New("A directory changed during interrupted removal. Its contents were preserved.")
	}
	return quarantine, pending.Quarantine, nil
}

func (u updater) applyCleanup(file, fingerprint string, remove func(*os.Root, string) error) (cleanupResult, error) {
	result := cleanupResult{Removed: []cleanupItem{}, Skipped: []cleanupItem{}}
	review, history, err := u.reviewCleanup(file)
	if err != nil {
		return result, err
	}
	if review.Fingerprint != fingerprint || len(review.Candidates) == 0 {
		return result, errors.New("The installation review changed. Review it again.")
	}
	active, link, err := cleanupLink(u.home, u.agent)
	if err != nil || active != history.Entries[len(history.Entries)-1].Name {
		return result, errors.New("The active installation changed after review.")
	}
	for index, item := range review.Candidates {
		entry := findInstallation(history.Entries, item.Name)
		current, currentLink, err := cleanupLink(u.home, u.agent)
		if err != nil || current != active || currentLink != link {
			item.Reason = "The active installation link changed"
		} else if err := u.removeVerified(file, &history, entry, remove); err != nil {
			item.Reason = err.Error()
		} else {
			result.Removed = append(result.Removed, item)
			continue
		}
		result.Skipped = append(result.Skipped, item)
		for _, remaining := range review.Candidates[index+1:] {
			remaining.Reason = "Review again after an interrupted removal"
			result.Skipped = append(result.Skipped, remaining)
		}
		break
	}
	return result, nil
}

func findInstallation(entries []installation, name string) installation {
	for _, entry := range entries {
		if entry.Name == name {
			return entry
		}
	}
	return installation{}
}

func (u updater) removeVerified(file string, history *installationHistory, entry installation, remove func(*os.Root, string) error) error {
	if !u.validInstallationName(entry) {
		return errors.New("The reviewed installation target is invalid.")
	}
	if history.Removal == nil {
		history.Removal = &pendingRemoval{Entry: entry, Quarantine: randomName(".removing-")}
	}
	pending := *history.Removal
	if pending.Entry != entry {
		return errors.New("Review the interrupted removal again.")
	}
	quarantine, name, err := u.quarantined(file, pending)
	if err != nil {
		return err
	}
	if quarantine == nil {
		if err := u.stageRemoval(file, history, pending); err != nil {
			return err
		}
		quarantine, name, err = u.quarantined(file, pending)
		if err != nil || quarantine == nil {
			return errors.New("The isolated installation could not be verified.")
		}
	}
	defer quarantine.Close()
	dir, err := openRecorded(quarantine, name, entry.Directory)
	if err != nil {
		return err
	}
	_, err = u.removableTree(dir, entry)
	dir.Close()
	if err != nil {
		return errors.New("The isolated installation changed. Its contents were preserved.")
	}
	if err := remove(quarantine, name); err != nil {
		return errors.New("Removal was interrupted. The checkpoint was kept.")
	}
	if err := syncDirectory(quarantine.Name()); err != nil {
		return errors.New("Could not confirm the removal. The checkpoint was kept.")
	}
	finishRemoval(history, entry)
	if err := saveHistory(file, *history); err != nil {
		return errors.New("The installation was removed. Review again to reconcile its checkpoint.")
	}
	return nil
}

func (u updater) stageRemoval(file string, history *installationHistory, pending pendingRemoval) error {
	dir, err := openRecorded(u.home, pending.Entry.Name, pending.Entry.Directory)
	if err != nil {
		return err
	}
	defer dir.Close()
	if _, err := u.removableTree(dir, pending.Entry); err != nil {
		return errors.New("The installation changed after review.")
	}
	if err := saveHistory(file, *history); err != nil {
		return errors.New("Could not save the removal checkpoint.")
	}
	state := filepath.Dir(u.cache)
	common, err := os.OpenRoot(state)
	if err != nil {
		return err
	}
	defer common.Close()
	original, err := filepath.Rel(state, filepath.Join(u.home.Name(), pending.Entry.Name))
	if err != nil {
		return err
	}
	destination, err := filepath.Rel(state, filepath.Join(filepath.Dir(file), pending.Quarantine))
	if err != nil || !filepath.IsLocal(original) || !filepath.IsLocal(destination) {
		return errors.New("The removal paths are outside their verified scope.")
	}
	info, err := common.Lstat(original)
	_, occupied := common.Lstat(destination)
	if err != nil || !info.IsDir() || identity(info) != pending.Entry.Directory || !errors.Is(occupied, os.ErrNotExist) {
		return errors.New("The installation directory changed after review.")
	}
	if err := common.Rename(original, destination); err != nil {
		return errors.New("Could not isolate the reviewed installation for removal.")
	}
	if err := errors.Join(syncDirectory(u.home.Name()), syncDirectory(filepath.Dir(file))); err != nil {
		return errors.New("Could not confirm isolation of the reviewed installation.")
	}
	return nil
}

func finishRemoval(history *installationHistory, entry installation) {
	for index, candidate := range history.Entries {
		if candidate == entry {
			history.Entries = append(history.Entries[:index], history.Entries[index+1:]...)
			break
		}
	}
	history.Removal = nil
}

func (u updater) includeUnknown(review *cleanupReview, known map[string]bool) error {
	home, err := u.home.Open(".")
	if err != nil {
		return err
	}
	defer home.Close()
	entries, err := home.ReadDir(installationScanLimit + 1)
	if err != nil && !errors.Is(err, io.EOF) {
		return err
	}
	if len(entries) > installationScanLimit {
		return errors.New("The guest home exceeds the installation review limit.")
	}
	for _, entry := range entries {
		name := entry.Name()
		if strings.HasPrefix(name, ".tugboat-"+u.agent+"-") && !known[name] {
			review.Protected = append(review.Protected, cleanupItem{Name: name, Reason: "No verified activation record"})
		}
	}
	return nil
}
