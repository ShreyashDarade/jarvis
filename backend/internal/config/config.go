// Package config reads runtime settings from the environment.
package config

import (
	"os"
	"path/filepath"
	"strconv"
	"strings"
)

type Config struct {
	Port        int    // browser-facing port
	AIPort      int    // internal port of the Python AI service
	AIDir       string // directory of the Python package
	PythonExe   string
	FrontendDir string
	AuditLog    string
	GatewayLog  string // this gateway's log file
	Root        string
}

// findRoot locates the project folder (the one containing ai/ and frontend/) so the app can be
// started from any directory: JARVIS_ROOT, then next to the executable, then the working directory.
func findRoot() string {
	if v := os.Getenv("JARVIS_ROOT"); v != "" {
		return v
	}
	var candidates []string
	if exe, err := os.Executable(); err == nil {
		candidates = append(candidates, filepath.Join(filepath.Dir(exe), ".."))
	}
	candidates = append(candidates, "..", ".")
	for _, c := range candidates {
		if st, err := os.Stat(filepath.Join(c, "ai")); err == nil && st.IsDir() {
			return c
		}
	}
	return ".."
}

// LoadDotEnv reads KEY=VALUE lines from <root>/.env into the environment without overriding anything
// already set. Values are never printed or logged.
func LoadDotEnv(root string) {
	data, err := os.ReadFile(filepath.Join(root, ".env"))
	if err != nil {
		return
	}
	for _, line := range strings.Split(string(data), "\n") {
		line = strings.TrimSpace(line)
		key, value, ok := strings.Cut(line, "=")
		if line == "" || strings.HasPrefix(line, "#") || !ok {
			continue
		}
		key, value = strings.TrimSpace(strings.TrimPrefix(strings.TrimSpace(key), "export ")), strings.TrimSpace(value)
		if len(value) >= 2 && (value[0] == '"' || value[0] == '\'') && value[len(value)-1] == value[0] {
			value = value[1 : len(value)-1]
		}
		if _, set := os.LookupEnv(key); !set && key != "" {
			_ = os.Setenv(key, value)
		}
	}
}

func FromEnv() Config {
	root := findRoot()
	LoadDotEnv(root)
	return Config{
		Port:        envInt("JARVIS_PORT", 8765),
		AIPort:      envInt("JARVIS_AI_PORT", 8766),
		AIDir:       envOr("JARVIS_AI_DIR", filepath.Join(root, "ai")),
		PythonExe:   envOr("JARVIS_PYTHON", "python"),
		FrontendDir: envOr("JARVIS_FRONTEND_DIR", filepath.Join(root, "frontend", "static")),
		AuditLog:    envOr("JARVIS_AUDIT_LOG", filepath.Join(root, "jarvis_audit.log")),
		GatewayLog:  envOr("JARVIS_GATEWAY_LOG", filepath.Join(root, "jarvis_gateway.log")),
		Root:        root,
	}
}

func envOr(key, def string) string {
	if v := os.Getenv(key); v != "" {
		return v
	}
	return def
}

func envInt(key string, def int) int {
	if v, err := strconv.Atoi(os.Getenv(key)); err == nil {
		return v
	}
	return def
}
