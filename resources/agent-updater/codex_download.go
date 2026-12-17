package main

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"syscall"
	"time"
)

const codexIdleLimit = 45 * time.Second

// The package lock covers the partial file across guests. Never append to a
// redirected, shared or non-private file, even after a previous process exited.
func (asset codexAsset) download(address, path string) error {
	file, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0600)
	if err != nil {
		return err
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Mode().Perm()&0077 != 0 || info.Size() > asset.Size {
		return errors.New("Invalid partial Codex download.")
	}
	stat := info.Sys().(*syscall.Stat_t)
	if int(stat.Uid) != os.Geteuid() || stat.Nlink != 1 {
		return errors.New("The partial Codex download is not private.")
	}
	if err := asset.transfer(address, file); err != nil {
		return err
	}
	hash := sha256.New()
	size, err := io.Copy(hash, io.NewSectionReader(file, 0, asset.Size+1))
	if err != nil {
		return err
	}
	if size != asset.Size || fmt.Sprintf("sha256:%x", hash.Sum(nil)) != asset.Digest {
		return errors.Join(errors.New("Codex release archive checksum failed."), os.Remove(path))
	}
	return file.Sync()
}

// Leave time for signature and guest checks within the host's 20-minute limit.
func (asset codexAsset) transfer(address string, file *os.File) error {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Minute)
	defer cancel()
	for attempt := 0; ; attempt++ {
		offset, err := file.Seek(0, io.SeekEnd)
		if err != nil || offset == asset.Size {
			return err
		}
		err = asset.request(ctx, address, file, offset)
		if err == nil || !interruptedTransfer(err) {
			return err
		}
		if attempt == 2 || ctx.Err() != nil {
			return errors.New("Codex download interrupted. Tugboat will retry on the next guest start.")
		}
		time.Sleep(250 * time.Millisecond << attempt)
	}
}

func interruptedTransfer(err error) bool {
	var network net.Error
	return errors.Is(err, io.ErrUnexpectedEOF) || errors.Is(err, io.EOF) ||
		errors.Is(err, syscall.ECONNRESET) || errors.As(err, &network) && network.Timeout()
}

func (asset codexAsset) request(ctx context.Context, address string, file *os.File, offset int64) error {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	idle := time.AfterFunc(codexIdleLimit, cancel)
	defer idle.Stop()
	err := asset.receive(ctx, address, file, offset, idle)
	if err != nil && ctx.Err() != nil {
		return context.DeadlineExceeded
	}
	return err
}

type progressReader struct {
	source io.Reader
	idle   *time.Timer
}

func (reader progressReader) Read(buffer []byte) (int, error) {
	n, err := reader.source.Read(buffer)
	if n > 0 {
		reader.idle.Reset(codexIdleLimit)
	}
	return n, err
}

func (asset codexAsset) receive(ctx context.Context, address string, file *os.File, offset int64, idle *time.Timer) error {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, address, nil)
	if err != nil {
		return err
	}
	request.Header.Set("Accept-Encoding", "identity")
	if offset > 0 {
		request.Header.Set("Range", fmt.Sprintf("bytes=%d-", offset))
	}
	// The transfer deadline and idle timer replace the fixed package timeout.
	downloader := http.Client{Transport: client.Transport, CheckRedirect: client.CheckRedirect}
	response, err := downloader.Do(request)
	if err != nil {
		return downloadError(err)
	}
	defer response.Body.Close()
	start, err := asset.responseStart(response, offset)
	if err != nil {
		return err
	}
	if start != offset {
		err = file.Truncate(0)
	}
	if err != nil {
		return err
	}
	remaining := asset.Size - start
	body := progressReader{response.Body, idle}
	written, err := io.Copy(io.NewOffsetWriter(file, start), io.LimitReader(body, remaining+1))
	if written > remaining {
		return errors.Join(errors.New("Codex download exceeds the advertised size."), file.Truncate(start))
	}
	if err != nil {
		return downloadError(err)
	}
	if written != remaining {
		return io.ErrUnexpectedEOF
	}
	return nil
}

func downloadError(err error) error {
	if interruptedTransfer(err) {
		return err
	}
	return errors.New("Could not download Codex. Check the Mac network connection and disk space.")
}
