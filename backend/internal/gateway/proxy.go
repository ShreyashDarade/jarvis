// Package gateway relays one browser WebSocket to the AI service, allowing only known message types.
package gateway

import (
	"context"
	"encoding/json"
	"log/slog"
	"strings"
	"sync/atomic"
	"time"

	"github.com/coder/websocket"
)

const (
	maxBrowserMsg = 1 << 20 // 1 MiB
	maxAIMsg      = 4 << 20 // 4 MiB (audio)
)

// Browser -> AI messages. Anything else is dropped and the connection closed.
// There is deliberately no approval message: permissions are decided once, at first-run setup.
var allowedFromBrowser = map[string]bool{
	"start": true, "audio": true, "stop": true,
	"hello": true, "get_state": true, "setup": true, "set_models": true, "refresh_models": true,
	"ui_log": true,
	// requests, memory and routines (all run in the AI service under the one-time setup policy)
	"submit": true, "stop_task": true, "queue_clear": true, "history": true,
	"routine_save": true, "routine_delete": true, "routine_run": true,
	"memory_reset": true, "resume": true, "resume_dismiss": true,
	"notes_delete": true, "tool_delete": true, "set_options": true,
}

// Dialer opens a connection to the AI service.
type Dialer func(ctx context.Context) (*websocket.Conn, error)

type Proxy struct {
	dial   Dialer
	active atomic.Bool
	log    *slog.Logger
}

func NewProxy(dial Dialer) *Proxy { return &Proxy{dial: dial, log: slog.Default()} }

// SetLogger sets where the proxy writes its stage and UI-click log lines.
func (p *Proxy) SetLogger(l *slog.Logger) {
	if l != nil {
		p.log = l
	}
}

func sendError(ctx context.Context, c *websocket.Conn, msg string) {
	b, _ := json.Marshal(map[string]string{"type": "error", "message": msg})
	_ = c.Write(ctx, websocket.MessageText, b)
}

func clip(s string, n int) string {
	s = strings.Map(func(r rune) rune {
		if r < 0x20 || r == 0x7f {
			return ' '
		}
		return r
	}, s)
	if len(s) > n {
		return s[:n]
	}
	return s
}

// Serve blocks until either side closes. Only one browser session may be active.
func (p *Proxy) Serve(ctx context.Context, browser *websocket.Conn) {
	defer browser.CloseNow()
	if !p.active.CompareAndSwap(false, true) {
		p.log.Warn("browser rejected: another session is already active")
		sendError(ctx, browser, "another session is already active")
		return
	}
	defer p.active.Store(false)
	began := time.Now()
	p.log.Info("browser connected")
	defer func() { p.log.Info("browser disconnected", "after", time.Since(began).Round(time.Millisecond).String()) }()

	ai, err := p.dial(ctx)
	if err != nil {
		p.log.Error("AI service unavailable", "err", err.Error())
		sendError(ctx, browser, "AI service unavailable")
		return
	}
	defer ai.CloseNow()
	browser.SetReadLimit(maxBrowserMsg)
	ai.SetReadLimit(maxAIMsg)

	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	done := make(chan struct{}, 2)
	var audioIn, audioOut, transcripts atomic.Int64
	defer func() {
		p.log.Info("relay totals", "audio_chunks_to_ai", audioIn.Load(), "audio_chunks_to_browser", audioOut.Load(), "transcript_events", transcripts.Load())
	}()

	go func() { // browser -> AI
		defer func() { done <- struct{}{} }()
		for {
			typ, data, err := browser.Read(ctx)
			if err != nil {
				return
			}
			var head struct {
				Type   string `json:"type"`
				Event  string `json:"event"`
				Target string `json:"target"`
				Detail string `json:"detail"`
			}
			if typ != websocket.MessageText || json.Unmarshal(data, &head) != nil || !allowedFromBrowser[head.Type] {
				p.log.Warn("browser message rejected", "type", clip(head.Type, 40))
				browser.Close(websocket.StatusPolicyViolation, "unsupported message")
				return
			}
			switch head.Type {
			case "audio":
				audioIn.Add(1)
			case "ui_log":
				p.log.Info("ui", "event", clip(head.Event, 30), "target", clip(head.Target, 80), "detail", clip(head.Detail, 120))
			default:
				p.log.Info("browser->ai", "type", head.Type)
			}
			if err := ai.Write(ctx, websocket.MessageText, data); err != nil {
				p.log.Error("write to AI failed", "err", err.Error())
				return
			}
		}
	}()
	go func() { // AI -> browser
		defer func() { done <- struct{}{} }()
		for {
			typ, data, err := ai.Read(ctx)
			if err != nil {
				return
			}
			var head struct {
				Type    string `json:"type"`
				State   string `json:"state"`
				Tool    string `json:"tool"`
				OK      *bool  `json:"ok"`
				Skipped bool   `json:"skipped"`
				Message string `json:"message"`
				Setup   *bool  `json:"setup"`
			}
			_ = json.Unmarshal(data, &head)
			switch head.Type {
			case "audio":
				audioOut.Add(1)
			case "transcript":
				transcripts.Add(1) // conversation text is private: counted, never logged
			case "tool_call":
				p.log.Info("ai->browser tool_call", "tool", head.Tool)
			case "tool_result":
				p.log.Info("ai->browser tool_result", "tool", head.Tool, "ok", head.OK != nil && *head.OK, "skipped", head.Skipped)
			case "status":
				p.log.Info("ai->browser status", "state", head.State)
			case "error":
				p.log.Warn("ai->browser error", "message", clip(head.Message, 200))
			case "state":
				p.log.Info("ai->browser state", "setup_done", head.Setup != nil && *head.Setup)
			default:
				p.log.Info("ai->browser", "type", head.Type)
			}
			if err := browser.Write(ctx, typ, data); err != nil {
				return
			}
		}
	}()
	<-done
}
