//go:build windows

package killswitch

import (
	"context"
	"syscall"
	"time"
)

var getAsyncKeyState = syscall.NewLazyDLL("user32.dll").NewProc("GetAsyncKeyState")

func down(vk uintptr) bool {
	r, _, _ := getAsyncKeyState.Call(vk)
	return r&0x8000 != 0
}

const (
	vkCtrl = 0x11
	vkAlt  = 0x12
	vkK    = 0x4B
	vkX    = 0x58
)

// WatchHotkey calls onPress when Ctrl+Alt+K is held, anywhere on the desktop (the kill switch: once).
func WatchHotkey(ctx context.Context, onPress func()) {
	watch(ctx, vkK, true, onPress)
}

// WatchStopHotkey calls onPress each time Ctrl+Alt+X is pressed, anywhere on the desktop. It stops the current work
// without ending the app, so it keeps listening after a press (once per press, not while the keys are held).
func WatchStopHotkey(ctx context.Context, onPress func()) {
	watch(ctx, vkX, false, onPress)
}

func watch(ctx context.Context, key uintptr, once bool, onPress func()) {
	go func() {
		t := time.NewTicker(50 * time.Millisecond)
		defer t.Stop()
		held := false
		for {
			select {
			case <-ctx.Done():
				return
			case <-t.C:
				pressed := down(vkCtrl) && down(vkAlt) && down(key)
				if pressed && !held {
					onPress()
					if once {
						return
					}
				}
				held = pressed
			}
		}
	}()
}
