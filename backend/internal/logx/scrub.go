package logx

import "regexp"

// keyShape matches anything shaped like an API key or bearer token: sk-..., AIza..., gsk_..., xai-...,
// "Bearer ...", gh?_.... The same shapes the AI service and the desktop app cut out.
var keyShape = regexp.MustCompile(`sk-(?:ant-|or-|proj-)?[A-Za-z0-9_\-]{16,}|AIza[0-9A-Za-z_\-]{30,}|gsk_[A-Za-z0-9]{20,}|xai-[A-Za-z0-9]{20,}|(?i:bearer)\s+[A-Za-z0-9._\-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}`)

const redacted = "[key removed]"

// Scrub cuts key-shaped text out of s.
func Scrub(s string) string { return keyShape.ReplaceAllString(s, redacted) }

// ScrubBytes is Scrub for a byte slice.
func ScrubBytes(b []byte) []byte { return keyShape.ReplaceAll(b, []byte(redacted)) }
