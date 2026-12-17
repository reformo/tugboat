package main

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"testing"
)

func cleanupFixture(t *testing.T, agent string) (updater, string, [3]string) {
	t.Helper()
	u, file := historyFixture(t, agent)
	return u, file, [3]string{
		activateFixture(t, u, file, "1.0.0"),
		activateFixture(t, u, file, "2.0.0"),
		activateFixture(t, u, file, "3.0.0"),
	}
}

func reviewedCleanup(t *testing.T, u updater, file string) cleanupReview {
	t.Helper()
	review, _, err := u.reviewCleanup(file)
	if err != nil {
		t.Fatal(err)
	}
	return review
}

func TestInstallationCleanupPreservesCurrentPreviousAndUnknownForBothAgents(t *testing.T) {
	for _, agent := range []string{"codex", "claude"} {
		t.Run(agent, func(t *testing.T) {
			u, file, names := cleanupFixture(t, agent)
			unknown := ".tugboat-" + agent + "-legacy"
			if err := u.home.Mkdir(unknown, 0700); err != nil {
				t.Fatal(err)
			}
			project := filepath.Join(filepath.Dir(u.cache), "sibling")
			for _, path := range []string{project, filepath.Join(u.cache, "trust"), filepath.Join(u.home.Name(), "transcript")} {
				if err := os.WriteFile(path, []byte("protected"), 0600); err != nil {
					t.Fatal(err)
				}
			}
			review := reviewedCleanup(t, u, file)
			if len(review.Candidates) != 1 || review.Candidates[0].Name != names[0] || len(review.Protected) != 3 {
				t.Fatalf("wrong review: %+v", review)
			}
			outcome, err := u.applyCleanup(file, review.Fingerprint, (*os.Root).RemoveAll)
			if err != nil || len(outcome.Removed) != 1 || len(outcome.Skipped) != 0 {
				t.Fatalf("unexpected outcome: %+v %v", outcome, err)
			}
			if _, err := u.home.Lstat(names[0]); !errors.Is(err, os.ErrNotExist) {
				t.Fatal("obsolete installation still exists")
			}
			for _, name := range []string{names[1], names[2], unknown, "transcript"} {
				if _, err := u.home.Lstat(name); err != nil {
					t.Fatal(err)
				}
			}
			for _, path := range []string{project, filepath.Join(u.cache, "trust")} {
				if body, err := os.ReadFile(path); err != nil || string(body) != "protected" {
					t.Fatalf("unrelated file changed: %v", err)
				}
			}
			active, err := u.linkTarget()
			if err != nil || active != names[2] {
				t.Fatalf("active link changed: %q %v", active, err)
			}
			executable := filepath.Join(u.home.Name(), active, u.binary())
			for _, trial := range []struct {
				args []string
				want string
			}{
				{[]string{"--version"}, "verified " + agent + " 3.0.0"},
				{[]string{"resume", filepath.Join(u.home.Name(), "transcript")}, "protected"},
			} {
				cmd := exec.Command(executable, trial.args...)
				cmd.Env = []string{"PATH=/usr/bin:/bin"}
				output, err := cmd.Output()
				if err != nil || string(output) != trial.want {
					t.Fatalf("retained installation returned %q: %v", output, err)
				}
			}
			if review := reviewedCleanup(t, u, file); len(review.Candidates) != 0 {
				t.Fatalf("duplicate work: %+v", review)
			}
		})
	}
}

func TestInstallationCleanupRefusesModifiedTargetsAndLateLinkSwitch(t *testing.T) {
	for _, change := range []string{"tampered-file", "receipt-missing", "active-link", "replacement", "permissions", "other-agent-link"} {
		t.Run(change, func(t *testing.T) {
			u, file, names := cleanupFixture(t, "codex")
			review := reviewedCleanup(t, u, file)
			if len(review.Candidates) != 1 {
				t.Fatalf("wrong initial review: %+v", review)
			}
			var err error
			switch change {
			case "tampered-file":
				err = u.home.WriteFile(filepath.Join(names[0], u.binary()), []byte("tampered"), 0700)
			case "receipt-missing":
				err = os.Remove(filepath.Join(u.packageDir("1.0.0"), "files.json"))
			case "active-link":
				err = u.activate(names[1])
			case "replacement":
				if err = u.home.Rename(names[0], "preserved"); err == nil {
					err = u.home.Mkdir(names[0], 0700)
				}
			case "permissions":
				err = u.home.Chmod(filepath.Join(names[0], u.binary()), 0777)
			case "other-agent-link":
				err = u.home.Symlink(names[0], ".tugboat-active-claude")
			}
			if err != nil {
				t.Fatal(err)
			}
			if result, err := u.applyCleanup(file, review.Fingerprint, (*os.Root).RemoveAll); err == nil {
				t.Fatalf("stale review applied: %+v", result)
			}
			if _, err := u.home.Lstat(names[0]); err != nil {
				t.Fatalf("reviewed path was removed: %v", err)
			}
		})
	}
}

func TestInstallationCleanupReconcilesAnInterruptedQuarantineAfterRestart(t *testing.T) {
	for _, partial := range []bool{false, true} {
		t.Run(map[bool]string{false: "intact", true: "partial"}[partial], func(t *testing.T) {
			u, file, names := cleanupFixture(t, "claude")
			review := reviewedCleanup(t, u, file)
			failed, err := u.applyCleanup(file, review.Fingerprint, func(root *os.Root, name string) error {
				if partial {
					if err := root.Remove(filepath.Join(name, u.binary())); err != nil {
						t.Fatal(err)
					}
				}
				return os.ErrPermission
			})
			if err != nil || len(failed.Removed) != 0 || len(failed.Skipped) != 1 {
				t.Fatalf("interruption was lost: %+v %v", failed, err)
			}
			if _, err := u.home.Lstat(names[0]); !errors.Is(err, os.ErrNotExist) {
				t.Fatal("obsolete installation was not isolated")
			}
			newHome, err := os.OpenRoot(u.home.Name())
			if err != nil {
				t.Fatal(err)
			}
			defer newHome.Close()
			u.home = newHome
			simulateRemount(t, file)
			checkpoint := recordedHistory(t, file)
			fresh := reviewedCleanup(t, u, file)
			if !reflect.DeepEqual(recordedHistory(t, file), checkpoint) {
				t.Fatal("storage review rewrote the removal checkpoint")
			}
			if partial {
				if len(fresh.Candidates) != 0 {
					t.Fatalf("replayed partial mutation: %+v", fresh)
				}
				return
			}
			if len(fresh.Candidates) != 1 || fresh.Fingerprint == review.Fingerprint {
				t.Fatalf("missing fresh approval: %+v", fresh)
			}
			if result, err := u.applyCleanup(file, fresh.Fingerprint, (*os.Root).RemoveAll); err != nil || len(result.Removed) != 1 {
				t.Fatalf("verified retry failed: %+v %v", result, err)
			}
		})
	}
}
