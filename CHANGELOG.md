# Changelog

## 0.4.0 — 2026-12-28

### Window pin & opacity (`/win`, `/pin`, `/alpha`)
- Toggle **Always on Top** (**Win+Alt+T**) and step opacity (**Win+Alt+Down** / **Win+Alt+Up**, clamped 20–100%) on the active window without opening the prompt
- Interactive `/win` blade (`/w`): fuzzy-filter open windows, **Enter** focuses, **Alt+T** pins/unpins, **Alt+←/→** adjusts opacity live, **Alt+0** resets
- Handles elevated/UIPI windows with clear toasts, guards against `UpdateLayeredWindow` corruption, preserves `LWA_COLORKEY`, restores `WS_EX_LAYERED` + repaints cleanly at 100%, and resets modified windows from the tray or on exit (`restore_windows_on_exit = true`)

### Timer & Pomodoro (`/timer`, `/pomo`)
- Unified `/timer` blade (aliases `/tm`, `/countdown`, `/pomo`, `/p`) combining Pomodoro (`25/5`, `50/10`, custom `/timer 40/10`) and countdown timers (`5m`–`30m`, `/timer 5m tea`, `/timer 1h 30m deploy`, `/timer 90s`, `/timer 2:30`)
- Draggable top-right floating HUD pill (amber focus / green break / indigo timer) with progress bar — click to pause/resume, right-click to open `/timer`, **Win+Alt+P** toggles start/pause
- Zero background threads (1 s UI timer armed only while running), chime + toast on finish

### Screen zoom & cursor loupe (`/zoom`, `/loupe`)
- Fullscreen zoom (**Ctrl+Alt+1** or `/zoom [2x|3x|live]`): mouse move pans, wheel/`+`/`-` zooms (1.25×–8×), **L** live refresh, **T** smooth/crisp scaling, **D** freehand draw (**R/G/B/Y/W** colors, **Ctrl+Z** undo, **E** clear, monitor-locked strokes), **C** copy zoomed view
- Click-through cursor pixel loupe (**Ctrl+Alt+2** or `/loupe [4]`) with center crosshair, color swatch, `#RRGGBB`, coordinates, and zoom readout, plus `/zoom pick` to copy the color under the cursor
- **Esc** (or right-click on fullscreen zoom) closes both overlays and frees all GDI memory immediately

### Search, real icons & inline folder browsing
- Real Windows shell/`.exe`/`.lnk`/special-folder/window icons via a bounded two-tier LRU cache with UNC safety and zero startup cost
- **Enter** on any folder (Unified, `/f`, nested browse, or folder keywords like `downloads`) drills directly into its contents inside Katana with cached `read_dir` and live filtering; `..` or **Esc** steps up
- **Shift+Enter** opens folders in Windows Explorer or selects files/apps (`explorer.exe /select,"<path>"`)
- Typing `/` shows only matching commands (never recents/history); calibrated 0–1 ranking, `.lnk`/`.exe` dedup, build-artifact filtering (keeping `target/release/*.exe`), 8-row home screen, 11-row `/` menu, and a slimmer separator-grouped tray menu

### Performance & memory
- Compact SoA parent-tree `NameIndex` (8 B hot span + 12 B cold meta, lazy path reconstruction, sparse 4 GiB+ maps, `shrink_to_fit()`), `regex` DFA/literal perf features, zero-alloc wildcard/substring fast paths, and incremental candidate-narrowing cache
- SQLite `auto_vacuum = INCREMENTAL` + memory/WAL caps + one-time freelist `VACUUM` + in-memory header caches for `/clip` and `/todo` (image BLOBs never cached in RAM)
- Non-blocking splash (`< 25 ms` boot to tray/hotkey), PE resource icon loading, cached GDI brushes/fonts + lazy backbuffer, `dwmapi.dll` leak fix, non-admin USN thread exit, and idle working-set trimming (~1.4 MiB idle WS)

## 0.3.9 — 2026-11-26

### Screen recording (`/rec`)
- `/rec` lists Record full screen, Record region, and Stop recording. **Ctrl+Alt+R** toggles full-screen recording (`rec_hotkey`)
- Region mode is a drag-to-select overlay. Capture and H.264 encode run on a worker thread (Desktop Duplication + Media Foundation), so the prompt stays responsive
- A corner dot and a red tray icon show while recording. Click the dot, use the tray menu, `/rec` stop, or the hotkey to stop
- A thin red border outlines the recorded region, just outside the captured pixels (on the monitor edge for full screen). The border is click-through, and both it and the dot are excluded from the capture
- Saves `%USERPROFILE%\Videos\Katana\Katana-YYYYMMDD-HHMMSS.mp4`, then a toast plus Open file and Open folder rows
- System audio (WASAPI loopback) and the default microphone are off unless `rec_audio_system` / `rec_audio_mic` are set. `rec_fps` defaults to 30 (clamped to 1–60). `rec_output_dir` overrides the folder
- One monitor at a time. The mouse cursor is not drawn into the video

### Launch
- Fix: running commands like `>powershell` no longer freezes Katana. The command runs on its own thread. Console programs get their own console; GUI programs are detached. A missing program stays in the overlay as an error row

## 0.3.8 — 2026-11-26

### Files (`/f`)
- File search indexes every file under each configured folder, including `.exe` and `target\release` build output. Extensions are not a filter
- Skipped directories come from `index_skip_dirs` in `%APPDATA%\Katana\config.toml`. The defaults still skip `node_modules` and `.git`, and no longer skip `target` or `dist`
- `index_dotfiles` (default true) and `index_max_depth` (default 24, clamped 1–64) control dotfiles and walk depth. An explicit empty skip list walks every directory name
- A query like `kestrel.exe` ranks the exact filename above a folder or `kestrel.css` that only matches the stem

## 0.3.7 — 2026-11-25

### Recents
- Enter remembers apps, files, folders, bookmarks, keyword lines (`g rust lifetimes`), `>` commands, URLs, and pasted clips. Newest first, capped at 50, in `%APPDATA%\Katana\recents.json`
- An empty prompt lists them above the commands. Tab and Shift+Tab move through them; Delete forgets one
- While typing, a matching recent ranks first and the rest of it shows in grey. Tab or → accepts it when the word is not a keyword prefix
- A clip recent stores only the clipboard row id. Deleting that clip, or clearing history, drops it

### Keywords
- Tab still completes a keyword prefix (`you` → `youtube `). Tab again cycles matches; Shift+Tab goes back
- Empty Tab still fills the last keyword when no recent is listed

## 0.3.6 — 2026-10-18

### Keywords
- **Tab** completes a keyword from a prefix (`you` → `youtube `). Tab again cycles matches; Shift+Tab goes back
- Empty Tab fills the last keyword you ran. Katana remembers it in `%APPDATA%\Katana\config.toml`

## 0.3.5 — 2026-10-08

### UI
- Clipboard history and the to-do list now scroll like file search (wheel, scrollbar, PgUp/PgDn)

## 0.3.4 — 2026-10-05

### UI
- The selected row is now deep indigo, so it stands out against the amber accent

## 0.3.3 — 2026-10-01

### Home
- Command rows no longer repeat the command name. The second line is only the description

## 0.3.2 — 2026-10-01

### Home
- `/k` and `/f` are no longer on the home list. Type them; Win+Alt+Space still opens files

### Keywords
- **Ctrl+V** (or Shift+Insert) after a URL keyword pastes the search. The text is percent-encoded into the address
- URL keywords open with the shell, not `cmd /C`, so a pasted `&` cannot start another program
- Paste is ignored for shell keywords (`ps`), `>`, and shortcuts that launch a program

### Todo
- `/` filters by progress and includes completed tasks: `/`, `/0..10`, `/10..`, `/50..`, `/100`, `/45..85`, `/..50`
- `%` still sets progress on the selected task
- Junk or an inverted range matches nothing. The bounds are bound parameters, not part of the SQL text
- `katana todo /100` is the same filter on the command line

## 0.3.1 — 2026-09-28

### Files (`/f`)
- Typing no longer hangs. File search matches the name directly instead of fuzzy-scanning the whole index on every keystroke
- `/f terminal.exe` finds Windows Terminal, not unrelated component exes
- Long names stay in the name column, so **Date modified** stays visible
- Program indexing no longer walks deep vendor trees (JetBrains, SDKs)

## 0.3.0 — 2026-09-28

### Files (`/f`)
- **Date modified** shows for files and folders, in local time
- **Ctrl+C** copies the full path of the selected file, folder, or program
- A file inside two crawled folders (Home and Documents) is listed once

### Launch
- Installed `.exe` files are indexed from Program Files and `%LOCALAPPDATA%\Programs`
- **PowerShell**, **Windows Terminal**, **Command Prompt**, and **Notepad** launch by name. No keyword required
- `g` is no longer on the home command list. `g rust` still searches Google

## 0.2.0 — 2026-09-08

Windows tray swiss knife. **Alt+Space** still opens the prompt.

### Clipboard (`/clip`) — **Win+Alt+C**
- Opens clipboard history from the hotkey
- Enter pastes into the last focused field (not clipboard-only)
- Image preview is reliable for history items (including typical Windows PNGs)

### Files (`/f`) — **Win+Alt+Space**
- Prompt opens as `/f ` so you can type immediately
- Explorer-style details table: name, date, type, size; click headers to sort
- Insertion caret (← → Home End, click to place); long queries scroll so the caret stays visible
- Scrollbar, mouse wheel, and Page Up/Down
- Empty `/f` lists **Documents, Downloads, Desktop, Pictures, Videos, Music, Home**
- Keywords: `documents`, `downloads`/`dl`, `desktop`, `pictures`/`pics`, `videos`, `music`, `home`
  (`docs` remains docs.rs)

### Screenshots
- `/sr` region · `/sw` window · `/sf` full browser page (scroll-stitch; otherwise window)
- Every capture goes to the **clipboard** and **Pictures\Katana**
- Click the toast to open the file
- Tray → **Open screenshots folder**

### Launch (combined `/k` / `/a` / `/cmd`)
- One blade: apps, keywords, bookmarks, plus **Run command**
- `/a`, `/cmd`, `/b` still work; they open the same list
- Failed commands (non-zero exit) keep the overlay open and **flash it red**

### Other
- **Esc** steps back one level (`/clip foo` → `/clip` → home → hide)
- Overlay sits next to the caret or mouse
- Tray → **Keep screen awake** (checked / highlighted when on), or `/awake`
- File-search stability: panics in the UI no longer take down the process; `/f` no longer stats hundreds of files per keystroke

### Notes
- Keep-awake lasts for this session only
- `>` still runs a shell line immediately
- Config remains `%APPDATA%\Katana`

## 0.1.0 — 2026-08

Initial public release.
