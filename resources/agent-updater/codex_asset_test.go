package main

import (
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"testing"
)

func TestCodexReleaseAsset(t *testing.T) {
	entry := func(size int64, digest string) string {
		return fmt.Sprintf(`{"name":%q,"size":%d,"digest":%q}`, codexArchive, size, digest)
	}
	digest := testAsset("archive").Digest
	valid := entry(maxPackage, digest)
	for _, assets := range []string{
		"", valid + "," + valid, entry(0, digest), entry(-1, digest),
		entry(maxPackage+1, digest), entry(3, ""), entry(3, "sha256:../../bad"),
		`{"name":"other","size":3}`, `{"size":"1"}`,
	} {
		data := fmt.Sprintf(`{"tag_name":"rust-v1.2.3","draft":false,"prerelease":false,"assets":[%s]}`, assets)
		if _, err := parseRelease("codex", []byte(data)); err == nil {
			t.Fatalf("accepted invalid asset %s", assets)
		}
	}
	if !(codexAsset{Size: maxPackage, Digest: digest}).valid() {
		t.Fatal("rejected maximum package size")
	}
}

func TestCodexPartialMustBePrivate(t *testing.T) {
	useTransport(t, func(*http.Request) (*http.Response, error) {
		t.Fatal("unexpected network access")
		return nil, nil
	})
	dir := t.TempDir()
	original := filepath.Join(dir, "original")
	if err := os.WriteFile(original, []byte("keep"), 0600); err != nil {
		t.Fatal(err)
	}
	for _, link := range []func(string, string) error{os.Symlink, os.Link} {
		path := filepath.Join(t.TempDir(), "package.part")
		if err := link(original, path); err != nil {
			t.Fatal(err)
		}
		if err := testAsset("abcdef").download(testAddress, path); err == nil {
			t.Fatal("accepted linked partial")
		}
	}
	if body, err := os.ReadFile(original); err != nil || string(body) != "keep" {
		t.Fatal("modified original file", err)
	}
}
