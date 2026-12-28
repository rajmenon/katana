//! Zero-thread Pomodoro counter + countdown timer driven by a 1s UI WM_TIMER.

use std::sync::Mutex;

const MAX_TIMER_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PomoPhase {
    Focus,
    ShortBreak,
    LongBreak,
}

impl PomoPhase {
    pub fn label(self) -> &'static str {
        match self {
            PomoPhase::Focus => "Focus",
            PomoPhase::ShortBreak => "Short break",
            PomoPhase::LongBreak => "Long break",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            PomoPhase::Focus => "FOCUS",
            PomoPhase::ShortBreak => "BREAK",
            PomoPhase::LongBreak => "LONG",
        }
    }

    pub fn is_break(self) -> bool {
        !matches!(self, PomoPhase::Focus)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PomoConfig {
    pub work_mins: u32,
    pub short_mins: u32,
    pub long_mins: u32,
    pub cycles: u32,
}

impl Default for PomoConfig {
    fn default() -> Self {
        Self {
            work_mins: 25,
            short_mins: 5,
            long_mins: 15,
            cycles: 4,
        }
    }
}

impl PomoConfig {
    fn clamped(self) -> Self {
        Self {
            work_mins: self.work_mins.clamp(1, 180),
            short_mins: self.short_mins.clamp(1, 60),
            long_mins: self.long_mins.clamp(1, 90),
            cycles: self.cycles.clamp(1, 12),
        }
    }

    fn secs_for(self, phase: PomoPhase) -> u64 {
        let mins = match phase {
            PomoPhase::Focus => self.work_mins,
            PomoPhase::ShortBreak => self.short_mins,
            PomoPhase::LongBreak => self.long_mins,
        };
        (mins as u64) * 60
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PomoSnapshot {
    pub phase: PomoPhase,
    pub remaining_secs: u64,
    pub total_secs: u64,
    pub paused: bool,
    pub completed: u32,
    pub cycles: u32,
    pub work_mins: u32,
    pub short_mins: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerSnapshot {
    pub label: String,
    pub remaining_secs: u64,
    pub total_secs: u64,
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockEvent {
    pub title: String,
    pub body: String,
    pub is_pomo: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudKind {
    Focus,
    Break,
    Timer,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HudSummary {
    pub kind: HudKind,
    pub text: String,
    pub sub: Option<String>,
    pub paused: bool,
    pub progress: f32,
}

#[derive(Debug, Clone)]
struct PomoState {
    phase: PomoPhase,
    remaining_secs: u64,
    total_secs: u64,
    paused: bool,
    completed: u32,
    session_cfg: PomoConfig,
}

#[derive(Debug, Clone)]
struct TimerState {
    label: String,
    remaining_secs: u64,
    total_secs: u64,
    paused: bool,
}

#[derive(Debug, Default)]
struct ClockState {
    default_cfg: PomoConfig,
    pomo: Option<PomoState>,
    timer: Option<TimerState>,
}

impl ClockState {
    fn new() -> Self {
        Self {
            default_cfg: PomoConfig::default(),
            pomo: None,
            timer: None,
        }
    }

    fn configure_pomo(&mut self, cfg: PomoConfig) {
        self.default_cfg = cfg.clamped();
    }

    fn pomo_start_with(&mut self, cfg: PomoConfig) {
        let cfg = cfg.clamped();
        let total = cfg.secs_for(PomoPhase::Focus);
        let completed = self.pomo.as_ref().map_or(0, |p| p.completed);
        self.pomo = Some(PomoState {
            phase: PomoPhase::Focus,
            remaining_secs: total,
            total_secs: total,
            paused: false,
            completed,
            session_cfg: cfg,
        });
    }

    fn pomo_start(&mut self) {
        self.pomo_start_with(self.default_cfg);
    }

    fn pomo_start_custom(&mut self, work_mins: u32, short_mins: u32) {
        let mut cfg = self.default_cfg;
        cfg.work_mins = work_mins.clamp(1, 180);
        cfg.short_mins = short_mins.clamp(1, 60);
        self.pomo_start_with(cfg);
    }

    /// Toggle start/pause for global hotkey. Returns `(started_or_running, snapshot)`.
    fn pomo_toggle_pause(&mut self) -> PomoSnapshot {
        match self.pomo.as_mut() {
            Some(p) => {
                p.paused = !p.paused;
            }
            None => {
                self.pomo_start();
            }
        }
        self.pomo_snapshot().expect("pomo initialized")
    }

    fn pomo_skip(&mut self) -> Option<ClockEvent> {
        let p = self.pomo.as_mut()?;
        Some(advance_pomo(p, false))
    }

    fn pomo_reset(&mut self) -> Option<PomoSnapshot> {
        let p = self.pomo.as_mut()?;
        p.completed = 0;
        p.phase = PomoPhase::Focus;
        let total = p.session_cfg.secs_for(PomoPhase::Focus);
        p.total_secs = total;
        p.remaining_secs = total;
        p.paused = true;
        self.pomo_snapshot()
    }

    fn pomo_stop(&mut self) -> bool {
        self.pomo.take().is_some()
    }

    fn pomo_snapshot(&self) -> Option<PomoSnapshot> {
        let p = self.pomo.as_ref()?;
        Some(PomoSnapshot {
            phase: p.phase,
            remaining_secs: p.remaining_secs,
            total_secs: p.total_secs,
            paused: p.paused,
            completed: p.completed,
            cycles: p.session_cfg.cycles,
            work_mins: p.session_cfg.work_mins,
            short_mins: p.session_cfg.short_mins,
        })
    }

    fn timer_start(&mut self, secs: u64, label: String) {
        let s = secs.clamp(1, MAX_TIMER_SECS);
        self.timer = Some(TimerState {
            label: label.trim().to_string(),
            remaining_secs: s,
            total_secs: s,
            paused: false,
        });
    }

    fn timer_toggle_pause(&mut self) -> Option<TimerSnapshot> {
        let t = self.timer.as_mut()?;
        t.paused = !t.paused;
        self.timer_snapshot()
    }

    fn timer_add(&mut self, secs: u64) -> Option<TimerSnapshot> {
        let t = self.timer.as_mut()?;
        t.remaining_secs = t.remaining_secs.saturating_add(secs).min(MAX_TIMER_SECS);
        t.total_secs = t.total_secs.max(t.remaining_secs);
        self.timer_snapshot()
    }

    fn timer_stop(&mut self) -> bool {
        self.timer.take().is_some()
    }

    fn timer_snapshot(&self) -> Option<TimerSnapshot> {
        let t = self.timer.as_ref()?;
        Some(TimerSnapshot {
            label: t.label.clone(),
            remaining_secs: t.remaining_secs,
            total_secs: t.total_secs,
            paused: t.paused,
        })
    }

    fn tick_one_second(&mut self) -> Vec<ClockEvent> {
        let mut events = Vec::new();
        if let Some(p) = self.pomo.as_mut() {
            if !p.paused {
                if p.remaining_secs > 1 {
                    p.remaining_secs -= 1;
                } else {
                    events.push(advance_pomo(p, true));
                }
            }
        }
        let timer_done = if let Some(t) = self.timer.as_mut() {
            if !t.paused {
                if t.remaining_secs > 1 {
                    t.remaining_secs -= 1;
                    None
                } else {
                    Some(t.label.clone())
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some(label) = timer_done {
            self.timer = None;
            let body = if label.is_empty() {
                "Countdown finished.".into()
            } else {
                format!("{label} — done.")
            };
            events.push(ClockEvent {
                title: "Timer done!".into(),
                body,
                is_pomo: false,
            });
        }
        events
    }

    fn any_running(&self) -> bool {
        self.pomo.as_ref().is_some_and(|p| !p.paused)
            || self.timer.as_ref().is_some_and(|t| !t.paused)
    }

    fn any_active(&self) -> bool {
        self.pomo.is_some() || self.timer.is_some()
    }

    fn hud_summary(&self) -> Option<HudSummary> {
        if let Some(p) = self.pomo.as_ref() {
            let kind = if p.phase.is_break() {
                HudKind::Break
            } else {
                HudKind::Focus
            };
            let prefix = if p.paused { "❚❚" } else { p.phase.short_label() };
            let text = format!("{prefix}  {}  #{}", format_mmss(p.remaining_secs), p.completed);
            let sub = self.timer.as_ref().map(|t| {
                let name = if t.label.is_empty() { "TMR" } else { t.label.as_str() };
                format!("{name} {}", format_mmss(t.remaining_secs))
            });
            let progress = if p.total_secs > 0 {
                1.0 - (p.remaining_secs as f32 / p.total_secs as f32)
            } else {
                0.0
            };
            return Some(HudSummary {
                kind,
                text,
                sub,
                paused: p.paused,
                progress: progress.clamp(0.0, 1.0),
            });
        }
        if let Some(t) = self.timer.as_ref() {
            let prefix = if t.paused { "❚❚" } else { "TMR" };
            let label = if t.label.is_empty() {
                String::new()
            } else {
                format!("  {}", t.label)
            };
            let text = format!("{prefix}  {}{label}", format_mmss(t.remaining_secs));
            let progress = if t.total_secs > 0 {
                1.0 - (t.remaining_secs as f32 / t.total_secs as f32)
            } else {
                0.0
            };
            return Some(HudSummary {
                kind: HudKind::Timer,
                text,
                sub: None,
                paused: t.paused,
                progress: progress.clamp(0.0, 1.0),
            });
        }
        None
    }

    fn tray_status(&self) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(p) = self.pomo.as_ref() {
            let st = if p.paused { " paused" } else { "" };
            parts.push(format!(
                "{} {} (#{}){st}",
                p.phase.label(),
                format_mmss(p.remaining_secs),
                p.completed
            ));
        }
        if let Some(t) = self.timer.as_ref() {
            let st = if t.paused { " paused" } else { "" };
            let lbl = if t.label.is_empty() {
                "Timer".into()
            } else {
                t.label.clone()
            };
            parts.push(format!("{lbl} {}{st}", format_mmss(t.remaining_secs)));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" · "))
        }
    }
}

fn advance_pomo(p: &mut PomoState, count_focus: bool) -> ClockEvent {
    match p.phase {
        PomoPhase::Focus => {
            if count_focus {
                p.completed = p.completed.saturating_add(1);
            }
            let is_long =
                count_focus && p.session_cfg.cycles > 0 && p.completed % p.session_cfg.cycles == 0;
            let next = if is_long {
                PomoPhase::LongBreak
            } else {
                PomoPhase::ShortBreak
            };
            let secs = p.session_cfg.secs_for(next);
            p.phase = next;
            p.total_secs = secs;
            p.remaining_secs = secs;
            p.paused = false;
            if count_focus {
                ClockEvent {
                    title: format!("Pomodoro #{} done!", p.completed),
                    body: format!("Starting {} ({}).", next.label(), format_mmss(secs)),
                    is_pomo: true,
                }
            } else {
                ClockEvent {
                    title: format!("Skipped to {}", next.label()),
                    body: format!("{} remaining (#{}).", format_mmss(secs), p.completed),
                    is_pomo: true,
                }
            }
        }
        PomoPhase::ShortBreak | PomoPhase::LongBreak => {
            let secs = p.session_cfg.secs_for(PomoPhase::Focus);
            p.phase = PomoPhase::Focus;
            p.total_secs = secs;
            p.remaining_secs = secs;
            p.paused = false;
            let next_num = p.completed.saturating_add(1);
            ClockEvent {
                title: format!("Break over — Focus #{next_num}"),
                body: format!("{} session started.", format_mmss(secs)),
                is_pomo: true,
            }
        }
    }
}

static STATE: Mutex<Option<ClockState>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut ClockState) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let st = g.get_or_insert_with(ClockState::new);
    f(st)
}

pub fn configure_pomo(cfg: PomoConfig) {
    with_state(|s| s.configure_pomo(cfg));
}

pub fn default_pomo_config() -> PomoConfig {
    with_state(|s| s.default_cfg)
}

#[allow(dead_code)]
pub fn pomo_start() -> PomoSnapshot {
    with_state(|s| {
        s.pomo_start();
        s.pomo_snapshot().expect("started")
    })
}

pub fn pomo_start_custom(work_mins: u32, short_mins: u32) -> PomoSnapshot {
    with_state(|s| {
        s.pomo_start_custom(work_mins, short_mins);
        s.pomo_snapshot().expect("started")
    })
}

pub fn pomo_toggle_pause() -> PomoSnapshot {
    with_state(ClockState::pomo_toggle_pause)
}

pub fn pomo_skip() -> Option<ClockEvent> {
    with_state(ClockState::pomo_skip)
}

pub fn pomo_reset() -> Option<PomoSnapshot> {
    with_state(ClockState::pomo_reset)
}

pub fn pomo_stop() -> bool {
    with_state(ClockState::pomo_stop)
}

pub fn pomo_snapshot() -> Option<PomoSnapshot> {
    with_state(|s| s.pomo_snapshot())
}

pub fn timer_start(secs: u64, label: String) -> TimerSnapshot {
    with_state(|s| {
        s.timer_start(secs, label);
        s.timer_snapshot().expect("started")
    })
}

pub fn timer_toggle_pause() -> Option<TimerSnapshot> {
    with_state(ClockState::timer_toggle_pause)
}

pub fn timer_add(secs: u64) -> Option<TimerSnapshot> {
    with_state(|s| s.timer_add(secs))
}

pub fn timer_stop() -> bool {
    with_state(ClockState::timer_stop)
}

pub fn timer_snapshot() -> Option<TimerSnapshot> {
    with_state(|s| s.timer_snapshot())
}

pub fn tick_one_second() -> Vec<ClockEvent> {
    with_state(ClockState::tick_one_second)
}

pub fn any_running() -> bool {
    with_state(|s| s.any_running())
}

pub fn any_active() -> bool {
    with_state(|s| s.any_active())
}

pub fn hud_summary() -> Option<HudSummary> {
    with_state(|s| s.hud_summary())
}

pub fn tray_status() -> Option<String> {
    with_state(|s| s.tray_status())
}

/// Non-blocking system chime when a Pomodoro phase or timer completes.
pub fn play_chime(is_pomo: bool) {
    #[cfg(windows)]
    unsafe {
        extern "system" {
            fn MessageBeep(utype: u32) -> i32;
        }
        // MB_ICONASTERISK (0x40) for Pomodoro, MB_OK (0x00) for countdown timer.
        let _ = MessageBeep(if is_pomo { 0x40 } else { 0x00 });
    }
    let _ = is_pomo;
}

/// Format seconds as `MM:SS` or `H:MM:SS`.
pub fn format_mmss(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Parse `"5m"`, `"90s"`, `"1h30m"`, `"2:30"`, `"1:05:00"`, or bare minutes `"10"`.
pub fn parse_duration(input: &str) -> Option<u64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        let secs = match parts.as_slice() {
            [m, sec] => {
                let mv = m.parse::<u64>().ok()?;
                let sv = sec.parse::<u64>().ok()?;
                if sv >= 60 {
                    return None;
                }
                mv.checked_mul(60)?.checked_add(sv)?
            }
            [h, m, sec] => {
                let hv = h.parse::<u64>().ok()?;
                let mv = m.parse::<u64>().ok()?;
                let sv = sec.parse::<u64>().ok()?;
                if mv >= 60 || sv >= 60 {
                    return None;
                }
                hv.checked_mul(3600)?
                    .checked_add(mv.checked_mul(60)?)?
                    .checked_add(sv)?
            }
            _ => return None,
        };
        return (secs > 0 && secs <= MAX_TIMER_SECS).then_some(secs);
    }

    if s.chars().all(|c| c.is_ascii_digit()) {
        let mins = s.parse::<u64>().ok()?;
        let secs = mins.checked_mul(60)?;
        return (secs > 0 && secs <= MAX_TIMER_SECS).then_some(secs);
    }

    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total: u64 = 0;
    let mut saw_unit = false;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start || i >= bytes.len() {
            return None;
        }
        let val = s[start..i].parse::<u64>().ok()?;
        let unit = bytes[i].to_ascii_lowercase();
        i += 1;
        let mult = match unit {
            b'h' => 3600,
            b'm' => 60,
            b's' => 1,
            _ => return None,
        };
        total = total.checked_add(val.checked_mul(mult)?)?;
        saw_unit = true;
    }
    if saw_unit && total > 0 && total <= MAX_TIMER_SECS {
        Some(total)
    } else {
        None
    }
}

/// Parse leading duration tokens + optional trailing label: `"1h 30m deploy"` -> `(5400, "deploy")`.
pub fn parse_timer_args(rest: &str) -> Option<(u64, String)> {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }
    let first = tokens[0];
    // Handle colon or bare numeric duration as single leading token.
    if first.contains(':') || first.chars().all(|c| c.is_ascii_digit()) {
        let secs = parse_duration(first)?;
        return Some((secs, tokens[1..].join(" ")));
    }
    // Consume consecutive unit tokens (`1h`, `30m`, `10s`, or compact `1h30m`).
    let mut total: u64 = 0;
    let mut consumed = 0usize;
    for tok in &tokens {
        if !tok.contains(':') && !tok.chars().all(|c| c.is_ascii_digit()) {
            if let Some(secs) = parse_duration(tok) {
                total = total.checked_add(secs)?;
                consumed += 1;
                continue;
            }
        }
        break;
    }
    if consumed == 0 || total == 0 || total > MAX_TIMER_SECS {
        return None;
    }
    Some((total, tokens[consumed..].join(" ")))
}

/// Parse custom Pomodoro durations: `"50/10"` -> `(50, 10)`, `"30"` -> `(30, 5)`.
pub fn parse_pomo_custom(rest: &str) -> Option<(u32, u32)> {
    let t = rest.trim();
    if t.is_empty() {
        return None;
    }
    if let Some((w, b)) = t.split_once('/') {
        let wm = w.trim().parse::<u32>().ok()?;
        let bm = b.trim().parse::<u32>().ok()?;
        if (1..=180).contains(&wm) && (1..=60).contains(&bm) {
            return Some((wm, bm));
        }
        return None;
    }
    let wm = t.parse::<u32>().ok()?;
    if (1..=180).contains(&wm) {
        Some((wm, 5))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_handles_units_colons_and_bare_minutes() {
        assert_eq!(parse_duration("5m"), Some(300));
        assert_eq!(parse_duration("90s"), Some(90));
        assert_eq!(parse_duration("1h30m"), Some(5400));
        assert_eq!(parse_duration("2H10S"), Some(7210));
        assert_eq!(parse_duration("2:30"), Some(150));
        assert_eq!(parse_duration("1:05:00"), Some(3900));
        assert_eq!(parse_duration("10"), Some(600));
        assert_eq!(parse_duration("0"), None);
        assert_eq!(parse_duration("0s"), None);
        assert_eq!(parse_duration("2:99"), None);
        assert_eq!(parse_duration("abc"), None);
        assert_eq!(parse_duration("25h"), None);
    }

    #[test]
    fn parse_timer_args_extracts_label_and_multi_tokens() {
        assert_eq!(parse_timer_args("5m tea"), Some((300, "tea".into())));
        assert_eq!(
            parse_timer_args("1h 30m deploy check"),
            Some((5400, "deploy check".into()))
        );
        assert_eq!(parse_timer_args("2:30 standup"), Some((150, "standup".into())));
        assert_eq!(parse_timer_args("10"), Some((600, String::new())));
        assert_eq!(parse_timer_args("tea"), None);
        assert_eq!(parse_timer_args(""), None);
    }

    #[test]
    fn parse_pomo_custom_validates_ranges() {
        assert_eq!(parse_pomo_custom("50/10"), Some((50, 10)));
        assert_eq!(parse_pomo_custom("40 / 8"), Some((40, 8)));
        assert_eq!(parse_pomo_custom("30"), Some((30, 5)));
        assert_eq!(parse_pomo_custom("0/5"), None);
        assert_eq!(parse_pomo_custom("25/90"), None);
        assert_eq!(parse_pomo_custom("pause"), None);
    }

    #[test]
    fn format_mmss_handles_hours() {
        assert_eq!(format_mmss(0), "00:00");
        assert_eq!(format_mmss(65), "01:05");
        assert_eq!(format_mmss(1499), "24:59");
        assert_eq!(format_mmss(3900), "1:05:00");
    }

    #[test]
    fn pomo_cycles_count_and_trigger_long_break() {
        let mut st = ClockState::new();
        st.configure_pomo(PomoConfig {
            work_mins: 1,
            short_mins: 1,
            long_mins: 2,
            cycles: 2,
        });
        st.pomo_start();
        assert_eq!(st.pomo_snapshot().unwrap().phase, PomoPhase::Focus);
        assert_eq!(st.pomo_snapshot().unwrap().completed, 0);

        // Complete focus #1 -> ShortBreak
        let mut evs = Vec::new();
        for _ in 0..60 {
            evs.extend(st.tick_one_second());
        }
        assert_eq!(evs.len(), 1);
        assert!(evs[0].title.contains("#1"));
        assert_eq!(st.pomo_snapshot().unwrap().phase, PomoPhase::ShortBreak);
        assert_eq!(st.pomo_snapshot().unwrap().completed, 1);

        // Pause freezes ticks
        st.pomo_toggle_pause();
        assert!(st.pomo_snapshot().unwrap().paused);
        assert!(st.tick_one_second().is_empty());
        assert_eq!(st.pomo_snapshot().unwrap().remaining_secs, 60);
        st.pomo_toggle_pause();

        // Skip short break -> Focus #2 (does not increment completed)
        let skip = st.pomo_skip().unwrap();
        assert!(skip.title.contains("Focus #2"));
        assert_eq!(st.pomo_snapshot().unwrap().completed, 1);

        // Complete focus #2 -> LongBreak (2 % 2 == 0)
        let mut last = None;
        for _ in 0..60 {
            for e in st.tick_one_second() {
                last = Some(e);
            }
        }
        assert!(last.unwrap().body.contains("Long break"));
        assert_eq!(st.pomo_snapshot().unwrap().phase, PomoPhase::LongBreak);
        assert_eq!(st.pomo_snapshot().unwrap().completed, 2);

        // Reset zeroes counter and pauses
        let reset = st.pomo_reset().unwrap();
        assert_eq!(reset.completed, 0);
        assert_eq!(reset.phase, PomoPhase::Focus);
        assert!(reset.paused);
    }

    #[test]
    fn countdown_timer_add_and_complete() {
        let mut st = ClockState::new();
        st.timer_start(2, "tea".into());
        assert!(st.any_running());
        assert_eq!(st.timer_add(2).unwrap().remaining_secs, 4);
        assert!(st.tick_one_second().is_empty());
        assert!(st.tick_one_second().is_empty());
        assert!(st.tick_one_second().is_empty());
        let done = st.tick_one_second();
        assert_eq!(done.len(), 1);
        assert!(!done[0].is_pomo);
        assert!(done[0].body.contains("tea"));
        assert!(!st.any_active());
    }
}
