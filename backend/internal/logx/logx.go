// Package logx opens the gateway's log file. Every stage and every UI click forwarded by the browser is
// written here (and to the console). Secrets are never passed to the logger: not API keys, not the
// per-launch token, not the internal AI secret.
package logx

import (
	"io"
	"log/slog"
	"os"
)

// New returns a logger writing to the console and to path, and a function that closes the file.
func New(path string) (*slog.Logger, func()) {
	var w io.Writer = os.Stdout
	closeFn := func() {}
	if f, err := os.OpenFile(path, os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0o644); err == nil {
		w = io.MultiWriter(os.Stdout, f)
		closeFn = func() { _ = f.Close() }
	}
	return slog.New(slog.NewTextHandler(w, &slog.HandlerOptions{Level: slog.LevelDebug})), closeFn
}
