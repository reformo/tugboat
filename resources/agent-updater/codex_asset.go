package main

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"regexp"
	"strings"
)

type codexAsset struct {
	Size   int64
	Digest string
}

var releaseDigest = regexp.MustCompile(`^sha256:[a-f0-9]{64}$`)

func (asset codexAsset) valid() bool {
	return asset.Size > 0 && asset.Size <= maxPackage && releaseDigest.MatchString(asset.Digest)
}

func parseCodexRelease(data []byte) (agentRelease, error) {
	var release struct {
		Tag               string `json:"tag_name"`
		Draft, Prerelease *bool
		Assets            []struct {
			Name string
			codexAsset
		}
	}
	if json.Unmarshal(data, &release) != nil || release.Draft == nil || *release.Draft || release.Prerelease == nil || *release.Prerelease {
		return agentRelease{}, errors.New("Invalid stable Codex release.")
	}
	version, tagged := strings.CutPrefix(release.Tag, "rust-v")
	if !tagged || !stableVersion.MatchString(version) {
		return agentRelease{}, errors.New("Invalid stable release version.")
	}
	var archive codexAsset
	for _, asset := range release.Assets {
		if asset.Name != codexArchive {
			continue
		}
		if archive.Size != 0 || !asset.valid() {
			return agentRelease{}, errors.New("Invalid Codex release archive metadata.")
		}
		archive = asset.codexAsset
	}
	if archive.Size == 0 {
		return agentRelease{}, errors.New("Missing Codex release archive.")
	}
	return agentRelease{version: version, archive: archive}, nil
}

func (asset codexAsset) responseStart(response *http.Response, offset int64) (int64, error) {
	if encoding := response.Header.Get("Content-Encoding"); encoding != "" && encoding != "identity" {
		return 0, errors.New("Unexpected Codex download encoding.")
	}
	switch response.StatusCode {
	case http.StatusOK:
		// A server may ignore Range. Replace the partial file with the full body.
		if response.Header.Get("Content-Range") != "" {
			return 0, errors.New("Unexpected Codex download range.")
		}
		offset = 0
	case http.StatusPartialContent:
		expected := fmt.Sprintf("bytes %d-%d/%d", offset, asset.Size-1, asset.Size)
		if offset == 0 || response.Header.Get("Content-Range") != expected {
			return 0, errors.New("Invalid Codex download range.")
		}
	default:
		return 0, errors.New("The Codex download is unavailable.")
	}
	if response.ContentLength != -1 && response.ContentLength != asset.Size-offset {
		return 0, errors.New("Invalid Codex download length.")
	}
	return offset, nil
}
