---
skills: [tx-record]
---

## Test recordings for PRs (`tx record`)

For every issue with visible UI, TUI, layout, keybinding, status-bar, or terminal-output behavior
(skip pure backend/storage refactors and state `N/A (non-visual change)` in the overview artifact):

1. **Record in a dedicated clean view of your `--fake-engine` dev instance:**
   - Follow the `tx-record` skill (`Dense 1K`: `1920x1080`, `FontSize 14`, `Padding 10`, `Wait+Screen`
     assertions, made-up session names, demo repo under `/tmp/<demo>`).
   - For visual bug fixes, record `before.mp4` on the unfixed base commit *before* editing code, then
     re-run the exact same `.tape` after the fix to produce `after.mp4` (1x for local HTML review)
     and a `2x` GIF (`--speed 2 --gif`) for the PR. For new features, record `after.mp4` and the
     `2x` GIF.
2. **Video privacy & quality check via Neon before any public upload:**
   - Before uploading any recording to GitHub, inspect the finished `.mp4` natively with Gemini Neon
     (which parses video directly):
     - If you are already running on Antigravity/Neon, read the `.mp4` directly with `read_file`.
     - Otherwise, spawn a short-lived read-only reviewer:
       ```bash
       tx create video-check --engine antigravity --model gemini-4-neon --effort 2 \
         --cwd /tmp --parent "$(tx whoami)" --tag "$(tx whoami)" \
         --prompt "Watch <mp4_path> with read_file. Reply to $(tx whoami) via tx send with PASS or FAIL: check for (1) any private info (real usernames, emails, personal paths, live remotes/sessions) and (2) whether the recording clearly shows <expected behavior> with crisp text/borders."
       ```
       Stop `video-check` as soon as it reports back. If it reports `FAIL`, fix the tape/fixture and
       re-record before uploading.
3. **Local HTML review artifact:**
   - Build a self-contained full-width HTML page with `tx record report` (using `--before`/`--after`
     for bug fixes or `--clip` for features) and publish it via
     `tx artifact create <report.html> --kind html --title "<issue> — test recording"` (never open it
     yourself; include its title in your handoff).
4. **Zero-bloat PR attachment (never commit recordings into git):**
   - Upload the verified `2x` GIF(s) to GitHub Release object storage (outside git history):
     ```bash
     URL=$(tx record upload after-2x.gif --name "pr-${PR_NUMBER}-after.gif")
     ```
   - Embed the returned URL inline in the PR body or comment (`![test recording]($URL)`, or a
     `Before` / `After` Markdown table for bug fixes). Never `git add` any `.mp4`, `.gif`, or
     `.tape` recording artifact into the PR branch.
