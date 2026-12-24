# Katana

<p align="center">
  <img src="icon.jpg" width="720" alt="Katana">
</p>

<p align="center"><strong>A Japanese swiss knife for Windows.</strong><br>
Fast. Small. Many-talented.</p>

Katana lives in the tray. Press **Alt+Space** and it is in your hands — one thin prompt, many blades. No webview, one process, a couple of megabytes. **Win+Alt+C** opens clipboard history; **Win+Alt+Space** opens file search.

## Blades

- **Search** files, folders, and apps as you type with real Windows shell/app icons. Wildcards `*.pdf`, `inv?ice.*` · regex `re:inv.*` or `/inv.*pdf/`
- **Launch** (`/k`, also `/a` `/cmd` `/b`) — apps, your keywords (`g rust`, `gh`, `docs`), browser bookmarks, and **Run command** for whatever you typed. `$P$` is whatever you type after a keyword; in a URL keyword that text is percent-encoded. **Tab** completes a keyword (Tab again cycles matches; Shift+Tab goes back). Empty Tab fills the last keyword you ran. Type the keyword, then **Ctrl+V** to paste the search. Type `powershell` or `terminal` to launch them; no keyword needed. `/k` and `/f` are not listed on the home screen; type them.
- **`/todo`** tasks with progress, same store as `katana todo` on the command line. `/` filters by progress and includes completed items: `/ 0..10`, `/10..`, `/50..`, `/100`, `/45..85`. `%` still sets progress on the selected task.
- **`/clip`** clipboard history (text and images). Enter pastes into the last focused field; Delete removes one. **Win+Alt+C**
- **`/shot`** and **PrintScreen** — `/sr` region, `/sw` window, `/sf` full browser page (otherwise window). Copy to clipboard **and** save under **Pictures\Katana**. Click the toast to open the file; tray → **Open screenshots folder**.
- **`/f`** Explorer-style details table with real icons: name, date modified, type, size. **Enter** on any folder drills into its contents inside Katana (type to filter live, `..` or **Esc** steps up). **Shift+Enter** opens the folder or selects the file/app in Windows Explorer. **Ctrl+C** copies the path. Empty `/f` lists **Documents, Downloads, Desktop, Pictures, Videos, Music, Home**. Keywords: `documents`, `downloads`, `desktop`, `pictures`, `videos`, `music`, `home`, `dl`.
- **`/win`** (alias `/w`) — list open windows, pin Always-on-Top (**Alt+T**), adjust opacity (**Alt+←/→**), or reset (**Alt+0**). Quick commands on the active window: **`/pin`** (`/top`, `/aot`) and **`/alpha`** (`/opacity`, `/op` — presets, `20..100`, `+10`/`-10`, or `reset`). Global hotkeys: **Win+Alt+T** pin, **Win+Alt+Down** / **Win+Alt+Up** opacity. Tray → **Windows (pin / opacity)…** and **Reset pinned & transparent windows**.
- Tray → **Keep screen awake** (checked / highlighted when on) · Shortcuts / Todos / Settings. Or `/awake` in the prompt.

Special commands start with **`/`**. Short forms: `/t` todo, `/c` clipboard, `/s` screenshot (`/sr` `/sw` `/sf`), `/w` windows (`/pin`, `/alpha`), `/k` launch (apps/shortcuts/cmd), `/f` files. Everything else is search. `>` still runs a shell line immediately.

**Alt+Space** opens Katana. **Win+Alt+C** clipboard. **Win+Alt+Space** files. **Win+Alt+T** pin window. **Win+Alt+Up/Down** window opacity. **Tab** completes keywords; empty Tab recalls the last one. **Esc** steps back one level (e.g. `/clip foo` → `/clip` → home); **Esc** on home hides. Home lists `/todo`, `/clip`, `/shot`, `/win`, `/awake`, `/settings` — not `/k` or `/f`. Todo: `+` add, Enter edit, `%` progress, `/` progress filter (completed included), **Alt+V** done. `/todo showall` lists every status. `katana todo /100` is the same filter on the command line.

## Download

**[Katana 0.3.6 for Windows](https://github.com/rajmenon/katana/releases/latest)** — `Katana-0.3.6-windows-x86_64.exe` (~2.9 MB). Run it; it stays in the tray. **Alt+Space** opens the prompt.

## Run

```
katana              # tray + hotkey
katana todo add "…" # same todo store as the prompt
```

From source: `cargo build --release -p katana`

Config: `%APPDATA%\Katana`.
