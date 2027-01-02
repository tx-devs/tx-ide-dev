---
name: tx-record
description: Use when recording isolated tx dev instances with VHS, burning the color-coded right-to-left keystroke bar into MP4/GIF, or assembling speed-controlled HTML review artifacts.
---

# Recording isolated `tx dev` instances (`tx record`)

`tx record` drives [VHS](https://github.com/charmbracelet/vhs) strictly against an isolated
`tx dev` instance, timestamps every executed shortcut and typed string live from VHS stdout,
burns a color-coded right-to-left bottom keybar directly into MP4/GIF outputs, and packages
self-contained full-width HTML review pages with `0.5x / 1x / 1.5x / 2x / 4x` speed controls.

It refuses `tx-ide` and dynamically strips all inherited `TMUX*` and `TX_*` variables (including
`TX_TMUX_SOCKET`) before verifying the resolved tmux socket belongs to the target dev instance.

## Commands

```bash
tx record run <instance> <tape> -o <out.mp4> [--speed <N>] [--gif [<out.gif>]] [--no-keybar] [--html <out.html>] [--title <title>] [--allow-real-engine]
tx record report -o <out.html> [--title <title>] [--before <mp4>] [--after <mp4>] [--compare-tape <tape>] [--clip <label>=<mp4>]... [--tape <file.tape>]...
tx record check <file.mp4> [--expect <description>] [--timeout <seconds>]
tx record upload <file.gif> --name <asset-name> [--repo <owner/repo>] [--tag pr-media]
tx record attach <instance> [view]
```

## Recommended Dense 1K tape template

Dense 1K (`1920x1080` at `FontSize 14`, ~208x57 grid = ~104x28 per pane in a 2x2 split) balances
multi-pane breathing room, readability, and small ~300 KB–1 MB MP4 files:

```tape
Set Shell "bash"
Set FontFamily "MesloLGS NF"
Set FontSize 14
Set Width 1920
Set Height 1080
Set Padding 10
Set Framerate 24
Set Theme "TokyoNight"
Set TypingSpeed 45ms

Hide
Type "exec tx-record attach my-dev rec-view"
Enter
Wait+Screen@8s /expected-header/
Show

# Drive actions and assert expected screens with Wait+Screen
Ctrl+A
Sleep 150ms
Type "t"
Wait+Screen@5s /NORMAL/
Sleep 800ms
Escape

Hide
Ctrl+A
Sleep 150ms
Type "d"
Sleep 400ms
```

## Workflow guidelines

1. **Record in a dedicated view:** Open a clean view (e.g. `TX_APPNAME=<dev> tx ui view open rec-view`)
   so recordings never collide with views the operator is inspecting.
2. **Use `Wait+Screen` assertions:** Prefer `Wait+Screen@5s /regex/` over long blind sleeps so
   broken states fail the recording immediately with a screen dump.
3. **Reset resident TUI cursors:** For resident popups like `timeline`, send `Type "9k"` after
   opening so repeated runs start from the top deterministically.
4. **Before / After bug fixes:** Run the same `.tape` before the fix (`before.mp4`) and after the
   fix (`after.mp4`), then assemble both with `tx record report -o review.html --before before.mp4 --after after.mp4 --compare-tape fix.tape`.
5. **Publish via `tx artifact`:** Share the review page with
   `tx artifact create review.html --kind html --title "<topic> — test recording"` and tell the
   operator the title (never open it yourself).
6. **Zero private content:** Always record `--fake-engine` dev instances with made-up session names
   and a clean demo directory (e.g. `/tmp/demo-repo`). Run `tx record check <out.mp4> --expect "..."`
   before uploading with `tx record upload` (which defaults to the current repo's `pr-media`
   pre-release).
