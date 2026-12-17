package main

import (
	"crypto/sha256"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"testing/synctest"
	"time"
)

const testAddress = "https://example.org/codex"

func testAsset(body string) codexAsset {
	return codexAsset{Size: int64(len(body)), Digest: fmt.Sprintf("sha256:%x", sha256.Sum256([]byte(body)))}
}

func useTransport(t *testing.T, handler transport) {
	previous := client.Transport
	t.Cleanup(func() { client.Transport = previous })
	client.Transport = handler
}

func TestCodexResumeAcrossUpdates(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		path := filepath.Join(t.TempDir(), "package.part")
		asset := testAsset("abcdef")
		var requests []string
		useTransport(t, func(request *http.Request) (*http.Response, error) {
			requests = append(requests, request.Header.Get("Range"))
			switch len(requests) {
			case 1:
				return &http.Response{StatusCode: 200, ContentLength: 6, Body: io.NopCloser(strings.NewReader("abc"))}, nil
			case 2, 3:
				<-request.Context().Done()
				return nil, request.Context().Err()
			default:
				return &http.Response{StatusCode: 206, ContentLength: 3, Header: http.Header{"Content-Range": {"bytes 3-5/6"}}, Body: io.NopCloser(strings.NewReader("def"))}, nil
			}
		})
		if err := asset.download(testAddress, path); err == nil || !strings.Contains(err.Error(), "interrupted") {
			t.Fatal("retry exhaustion", err)
		}
		if body, err := os.ReadFile(path); err != nil || string(body) != "abc" {
			t.Fatal("lost partial download", err)
		}
		if err := asset.download(testAddress, path); err != nil {
			t.Fatal(err)
		}
		if err := asset.download(testAddress, path); err != nil || strings.Join(requests, ",") != ",bytes=3-,bytes=3-,bytes=3-" {
			t.Fatal("incorrect range or repeated complete download", requests, err)
		}
	})
}

func TestCodexSlowProgress(t *testing.T) {
	t.Run("past the old deadline", func(t *testing.T) { slowTransfer(t, 11, true) })
	t.Run("total deadline", func(t *testing.T) { slowTransfer(t, 30, false) })
}

func slowTransfer(t *testing.T, size int, complete bool) {
	synctest.Test(t, func(t *testing.T) {
		useTransport(t, func(request *http.Request) (*http.Response, error) {
			reader, writer := io.Pipe()
			go func() {
				defer writer.Close()
				for range size {
					select {
					case <-request.Context().Done():
						return
					case <-time.After(40 * time.Second):
					}
					if _, err := writer.Write([]byte("x")); err != nil {
						return
					}
				}
			}()
			return &http.Response{StatusCode: 200, ContentLength: int64(size), Body: reader}, nil
		})
		path := filepath.Join(t.TempDir(), "slow")
		start := time.Now()
		err := testAsset(strings.Repeat("x", size)).download(testAddress, path)
		if (err == nil) != complete {
			t.Fatal("wrong completion status", err)
		}
		if !complete {
			info, err := os.Stat(path)
			if err != nil || info.Size() != 22 || time.Since(start) != 15*time.Minute {
				t.Fatal("deadline did not preserve the 22 completed writes", err)
			}
		}
	})
}

func TestCodexResumeResponses(t *testing.T) {
	for _, test := range []struct {
		name, contentRange, body string
		status                   int
		length                   int64
		want                     string
	}{
		{"range ignored", "", "abcdef", 200, 6, "abcdef"},
		{"wrong offset", "bytes 2-5/6", "cdef", 206, 4, "abc"},
		{"wrong total", "bytes 3-5/8", "def", 206, 3, "abc"},
		{"missing range", "", "def", 206, 3, "abc"},
		{"wrong length", "bytes 3-5/6", "def", 206, 5, "abc"},
		{"oversized response", "bytes 3-5/6", "defgh", 206, -1, "abc"},
		{"unsatisfiable", "", "", 416, 0, "abc"},
		{"corrupt", "bytes 3-5/6", "xyz", 206, 3, ""},
	} {
		t.Run(test.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "package.part")
			if err := os.WriteFile(path, []byte("abc"), 0600); err != nil {
				t.Fatal(err)
			}
			useTransport(t, func(request *http.Request) (*http.Response, error) {
				if request.Header.Get("Range") != "bytes=3-" || request.Header.Get("Accept-Encoding") != "identity" {
					t.Fatal("missing range or identity encoding")
				}
				return &http.Response{StatusCode: test.status, ContentLength: test.length, Header: http.Header{"Content-Range": {test.contentRange}}, Body: io.NopCloser(strings.NewReader(test.body))}, nil
			})
			err := testAsset("abcdef").download(testAddress, path)
			if (err == nil) != (test.want == "abcdef") {
				t.Fatal("unexpected download result", err)
			}
			body, err := os.ReadFile(path)
			if test.want == "" && os.IsNotExist(err) {
				return
			}
			if err != nil || string(body) != test.want || test.want == "" {
				t.Fatal("unexpected retained bytes", string(body), err)
			}
		})
	}
}
