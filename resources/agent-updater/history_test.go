package main

import (
	"os"
	"path/filepath"
	"testing"
)

func historyFixture(t *testing.T, agent string) (updater, string) {
	t.Helper()
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	state := filepath.Join(root, ".brig")
	homePath := filepath.Join(state, "tugboat-project-homes", "fixture")
	cache := filepath.Join(state, "agent-packages")
	recordPath := filepath.Join(cache, "projects", "fixture")
	for _, path := range []string{homePath, recordPath} {
		if err := os.MkdirAll(path, 0700); err != nil {
			t.Fatal(err)
		}
	}
	home, err := os.OpenRoot(homePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { home.Close() })
	return updater{agent: agent, home: home, cache: cache, environment: "0123456789abcdef0123456789abcdef"},
		filepath.Join(recordPath, agent+".json.installations")
}

func stagedInstallation(t *testing.T, u updater, version string) (string, manifest) {
	t.Helper()
	payload := filepath.Join(u.packageDir(version), "payload")
	binary := filepath.Join(payload, u.binary())
	if err := os.MkdirAll(filepath.Dir(binary), 0700); err != nil {
		t.Fatal(err)
	}
	program := "#!/bin/sh\ncase \"${1:-}\" in\nresume) /bin/cat \"$2\" ;;\n*) printf '%s' 'verified " + u.agent + " " + version + "' ;;\nesac\n"
	if err := os.WriteFile(binary, []byte(program), 0700); err != nil {
		t.Fatal(err)
	}
	files, err := inventory(payload)
	if err != nil {
		t.Fatal(err)
	}
	if err := atomicJSON(filepath.Join(u.packageDir(version), "files.json"), files); err != nil {
		t.Fatal(err)
	}
	name, err := u.stage(version, files)
	if err != nil {
		t.Fatal(err)
	}
	return name, files
}

func activateFixture(t *testing.T, u updater, file, version string) string {
	t.Helper()
	history, err := u.readHistory(file)
	if err != nil {
		t.Fatal(err)
	}
	name, files := stagedInstallation(t, u, version)
	if err := u.activateVerified(file, &history, name, version, files, false); err != nil {
		t.Fatal(err)
	}
	return name
}

func TestInstallationHistoryRetainsOrderAcrossRepeatedVersionsAndAgents(t *testing.T) {
	u, file := historyFixture(t, "codex")
	sibling := u
	sibling.agent = "claude"
	siblingFile := filepath.Join(filepath.Dir(file), "claude.json.installations")
	claude := activateFixture(t, sibling, siblingFile, "1.0.0")
	a := activateFixture(t, u, file, "1.0.0")
	b := activateFixture(t, u, file, "2.0.0")
	c := activateFixture(t, u, file, "3.0.0")
	history, err := u.readHistory(file)
	if err != nil || len(history.Entries) != 3 || history.Entries[0].Name != a ||
		history.Entries[1].Name != b || history.Entries[2].Name != c {
		t.Fatalf("lost activation sequence: %+v, %v", history, err)
	}
	replacement := activateFixture(t, u, file, "3.0.0")
	history, err = u.readHistory(file)
	if err != nil || len(history.Entries) != 4 || history.Entries[2].Name != c ||
		history.Entries[3].Name != replacement || replacement == c {
		t.Fatalf("same version replaced verified order: %+v, %v", history, err)
	}
	other, err := sibling.readHistory(siblingFile)
	if err != nil || len(other.Entries) != 1 || other.Entries[0].Name != claude {
		t.Fatalf("other agent history changed: %+v, %v", other, err)
	}
}

func TestInstallationHistoryReconcilesBothSidesOfTheLinkSwitch(t *testing.T) {
	u, file := historyFixture(t, "codex")
	a := activateFixture(t, u, file, "1.0.0")
	for _, switched := range []bool{false, true} {
		history, err := u.readHistory(file)
		if err != nil {
			t.Fatal(err)
		}
		name, files := stagedInstallation(t, u, "2.0.0")
		entry, err := u.activationRecord(name, "2.0.0", files, false)
		if err != nil {
			t.Fatal(err)
		}
		history.Pending = &pendingActivation{Previous: a, Next: entry}
		if err := saveHistory(file, history); err != nil {
			t.Fatal(err)
		}
		if switched {
			if err := u.activate(name); err != nil {
				t.Fatal(err)
			}
		}
		reopened, err := u.readHistory(file)
		if err != nil {
			t.Fatal(err)
		}
		if err := u.reconcileActivation(&reopened); err != nil {
			t.Fatal(err)
		}
		if reopened.Pending != nil || (len(reopened.Entries) == 2) != switched ||
			reopened.Entries[0].Name != a {
			t.Fatalf("wrong reconciled history: %+v", reopened)
		}
	}
	// Failed verification must leave the earlier activation and the evidence.
	history, err := u.readHistory(file)
	if err != nil {
		t.Fatal(err)
	}
	tampered := filepath.Join(u.home.Name(), history.Pending.Next.Name, u.binary())
	if err := os.WriteFile(tampered, []byte("tampered"), 0700); err != nil {
		t.Fatal(err)
	}
	if u.reconcileActivation(&history) == nil || history.Pending == nil || history.Entries[0].Name != a {
		t.Fatal("tampered pending activation was accepted")
	}
	if err := u.activate("missing-target"); err != nil {
		t.Fatal(err)
	}
	if u.reconcileActivation(&history) == nil || history.Pending == nil {
		t.Fatal("broken link discarded activation evidence")
	}
}

func TestUnknownPreUpgradeInstallationDoesNotEnterVerifiedHistory(t *testing.T) {
	u, file := historyFixture(t, "codex")
	unknown := ".tugboat-codex-0.172.0"
	if err := u.home.Mkdir(unknown, 0700); err != nil {
		t.Fatal(err)
	}
	if err := u.activate(unknown); err != nil {
		t.Fatal(err)
	}
	current := activateFixture(t, u, file, "2.0.0")
	history, err := u.readHistory(file)
	if err != nil || len(history.Entries) != 1 || history.Entries[0].Name != current {
		t.Fatalf("unknown legacy directory gained activation evidence: %+v, %v", history, err)
	}
	if _, err := u.home.Lstat(unknown); err != nil {
		t.Fatal("legacy directory changed")
	}
}
