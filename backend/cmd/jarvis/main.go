// Command jarvis: composition root. Starts the AI service, the HTTP gateway and the kill switch.
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"log"
	"log/slog"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"runtime"
	"syscall"
	"time"

	"github.com/coder/websocket"

	"jarvis/backend/internal/config"
	"jarvis/backend/internal/gateway"
	"jarvis/backend/internal/httpapi"
	"jarvis/backend/internal/killswitch"
	"jarvis/backend/internal/logx"
	"jarvis/backend/internal/security"
	"jarvis/backend/internal/supervisor"
)

func main() {
	cfg := config.FromEnv() // also loads the repo-root .env without overriding the real environment
	if os.Getenv("OPENAI_API_KEY") == "" {
		log.Fatal("OPENAI_API_KEY is not set in the environment or the repo-root .env")
	}
	lg, closeLog := logx.New(cfg.GatewayLog)
	defer closeLog()
	lg.Info("gateway starting", "port", cfg.Port, "ai_port", cfg.AIPort, "root", cfg.Root, "log", cfg.GatewayLog)

	webToken, err := security.NewToken()
	check(err)
	aiSecret, err := security.NewToken()
	check(err)

	ai := &supervisor.PythonService{Exe: cfg.PythonExe, Dir: cfg.AIDir, Port: cfg.AIPort, Secret: aiSecret}
	check(ai.Start())
	lg.Info("AI service started")

	sw := killswitch.New(&killswitch.FileAuditor{Path: cfg.AuditLog}, os.Exit, ai, supervisor.SandboxReaper{})
	sw.Log = lg

	proxy := gateway.NewProxy(func(ctx context.Context) (*websocket.Conn, error) {
		c, _, err := websocket.Dial(ctx, ai.URL(), nil)
		return c, err
	})
	proxy.SetLogger(lg)
	handler := httpapi.NewHandler(httpapi.Deps{
		Guard:    security.NewGuard(webToken, cfg.Port),
		Frontend: os.DirFS(cfg.FrontendDir),
		Proxy:    proxy,
		Killer:   sw,
		Log:      lg,
	})

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	killswitch.WatchHotkey(ctx, func() { sw.Trigger("hotkey Ctrl+Alt+K", 0) })
	killswitch.WatchStopHotkey(ctx, func() { stopWork(ctx, lg, ai, cfg.AuditLog, "hotkey Ctrl+Alt+X") })
	go func() {
		<-ctx.Done()
		sw.Trigger("Ctrl+C", 0)
	}()

	addr := fmt.Sprintf("127.0.0.1:%d", cfg.Port)
	url := "http://" + addr
	fmt.Printf("Jarvis on %s   Kill switch: Ctrl+Alt+K, the red button, or Ctrl+C   Stop the current work: Ctrl+Alt+X\n", url)
	if runtime.GOOS == "windows" && os.Getenv("JARVIS_NO_BROWSER") == "" {
		_ = exec.Command("rundll32", "url.dll,FileProtocolHandler", url).Start()
	}
	srv := &http.Server{Addr: addr, Handler: handler, ReadHeaderTimeout: 10 * time.Second}
	lg.Info("listening", "addr", addr)
	err = srv.ListenAndServe()
	lg.Error("server stopped", "err", err.Error())
	closeLog()
	log.Fatal(err)
}

// stopWork tells the AI service to stop what it is doing (the running request, the voice model's tool calls, the
// queue) without ending the app. It opens its own short connection, so it works with no browser attached.
func stopWork(ctx context.Context, lg *slog.Logger, ai *supervisor.PythonService, auditPath, reason string) {
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	c, _, err := websocket.Dial(ctx, ai.URL(), nil)
	if err != nil {
		lg.Error("stop hotkey: AI service unreachable", "err", err.Error())
		return
	}
	defer c.CloseNow()
	msg, _ := json.Marshal(map[string]string{"type": "stop_task", "reason": reason})
	if err := c.Write(ctx, websocket.MessageText, msg); err != nil {
		lg.Error("stop hotkey: write failed", "err", err.Error())
		return
	}
	// Wait for the answer so the request is not dropped when this connection closes.
	_, _, _ = c.Read(ctx)
	lg.Warn("stop requested", "reason", reason)
	(&killswitch.FileAuditor{Path: auditPath}).Record("stop_work", map[string]any{"reason": reason})
}

func check(err error) {
	if err != nil {
		log.Fatal(err)
	}
}
