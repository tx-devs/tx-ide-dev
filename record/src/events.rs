//! Parsing, normalization, and coalescing of live VHS stdout command logs into keystroke events.

/// Visual classification of a recorded keystroke event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// Tmux prefix shortcut chord (e.g. `Ctrl+A` followed by `t`).
    Chord,
    /// Single navigation/action key, control key, or vim count motion (e.g. `j`, `Esc`, `9k`).
    Key,
    /// Multi-character typed text string (e.g. `"cache"`).
    Typed,
}

/// One normalized keystroke event in output video seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyEvent {
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub kind: EventKind,
    pub keys: Vec<String>,
    pub text: String,
}

impl KeyEvent {
    /// Label used when this event appears in the smaller history trail.
    pub fn trail_label(&self, timestamp_seconds: f64) -> String {
        match self.kind {
            EventKind::Chord => self.keys.join(" "),
            EventKind::Key => self.keys.first().cloned().unwrap_or_default(),
            EventKind::Typed => {
                let (visible, _) = self.progressive_text(timestamp_seconds);
                format!("\"{visible}\"")
            }
        }
    }

    /// Progressively reveals typed characters across `[start_seconds, end_seconds]`.
    pub fn progressive_text(&self, timestamp_seconds: f64) -> (String, bool) {
        if self.kind != EventKind::Typed {
            return (self.text.clone(), false);
        }
        let characters: Vec<char> = self.text.chars().collect();
        if characters.is_empty() {
            return (String::new(), false);
        }
        let span = (self.end_seconds - self.start_seconds).max(0.04);
        let fraction = ((timestamp_seconds - self.start_seconds) / span).clamp(0.0, 1.0);
        let count =
            ((fraction * characters.len() as f64).ceil() as usize).clamp(1, characters.len());
        let visible: String = characters.into_iter().take(count).collect();
        let typing_active = timestamp_seconds < self.end_seconds + 0.08;
        (visible, typing_active)
    }
}

/// One coalesced item for the chronological right-to-left keybar.
#[derive(Clone, Debug)]
pub struct CoalescedEvent {
    pub kind: EventKind,
    pub trail_label: String,
    pub repeat_count: usize,
    pub latest: KeyEvent,
}

struct RawCommand {
    start_seconds: f64,
    end_seconds: f64,
    kind: RawKind,
}

enum RawKind {
    Control(String),
    Key(String),
    Typed(String),
}

fn is_vim_count_motion(text: &str) -> bool {
    let mut characters = text.chars();
    let Some(last) = characters.next_back() else {
        return false;
    };
    if !matches!(last, 'h' | 'j' | 'k' | 'l') {
        return false;
    }
    let digits = characters.as_str();
    !digits.is_empty() && digits.chars().all(|character| character.is_ascii_digit())
}

/// Parses live `(wall_seconds_since_show, stdout_line)` logs from VHS into normalized events,
/// scaled to match the final output video duration (including any `--speed` factor).
pub fn parse_vhs_log(
    raw_logs: &[(f64, String)],
    wall_duration_seconds: f64,
    output_duration_seconds: f64,
) -> Vec<KeyEvent> {
    let scale = if wall_duration_seconds > 0.0 {
        output_duration_seconds / wall_duration_seconds
    } else {
        1.0
    };

    let mut parsed = Vec::new();
    for (index, (relative_seconds, command)) in raw_logs.iter().enumerate() {
        let next_relative = raw_logs
            .get(index + 1)
            .map(|(timestamp, _)| *timestamp)
            .unwrap_or(wall_duration_seconds);
        let start_seconds = relative_seconds * scale;
        let end_seconds = (next_relative * scale).max(start_seconds + 0.05);
        let trimmed = command.trim();

        if trimmed.is_empty() || trimmed.starts_with("Sleep ") || trimmed.starts_with("Wait ") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Ctrl ") {
            let key = rest.trim();
            if !key.is_empty() {
                parsed.push(RawCommand {
                    start_seconds,
                    end_seconds: start_seconds + 0.12,
                    kind: RawKind::Control(format!("Ctrl+{key}")),
                });
            }
        } else if let Some(rest) = trimmed.strip_prefix("Alt ") {
            let key = rest.trim();
            if !key.is_empty() {
                parsed.push(RawCommand {
                    start_seconds,
                    end_seconds: start_seconds + 0.12,
                    kind: RawKind::Key(format!("Alt+{key}")),
                });
            }
        } else if trimmed.starts_with("Escape") {
            parsed.push(RawCommand {
                start_seconds,
                end_seconds: start_seconds + 0.12,
                kind: RawKind::Key("Esc".to_owned()),
            });
        } else if trimmed.starts_with("Enter") {
            parsed.push(RawCommand {
                start_seconds,
                end_seconds: start_seconds + 0.12,
                kind: RawKind::Key("Enter".to_owned()),
            });
        } else if trimmed.starts_with("Tab") {
            parsed.push(RawCommand {
                start_seconds,
                end_seconds: start_seconds + 0.12,
                kind: RawKind::Key("Tab".to_owned()),
            });
        } else if trimmed.starts_with("Space") {
            parsed.push(RawCommand {
                start_seconds,
                end_seconds: start_seconds + 0.12,
                kind: RawKind::Key("Space".to_owned()),
            });
        } else if trimmed.starts_with("Backspace") {
            parsed.push(RawCommand {
                start_seconds,
                end_seconds: start_seconds + 0.12,
                kind: RawKind::Key("BS".to_owned()),
            });
        } else if let Some(arrow) = parse_arrow_key(trimmed) {
            parsed.push(RawCommand {
                start_seconds,
                end_seconds: start_seconds + 0.12,
                kind: RawKind::Key(arrow.to_owned()),
            });
        } else if let Some(typed) = trimmed.strip_prefix("Type ") {
            if typed.chars().count() == 1 || is_vim_count_motion(typed) {
                parsed.push(RawCommand {
                    start_seconds,
                    end_seconds: start_seconds + 0.12,
                    kind: RawKind::Key(typed.to_owned()),
                });
            } else if !typed.is_empty() {
                parsed.push(RawCommand {
                    start_seconds,
                    end_seconds,
                    kind: RawKind::Typed(typed.to_owned()),
                });
            }
        }
    }

    // Merge `Ctrl+A` followed shortly by a single key into a literal prefix chord (`Ctrl+A <key>`).
    let chord_gap_seconds = 0.45 * scale.min(1.0);
    let mut events = Vec::new();
    let mut index = 0;
    while index < parsed.len() {
        let current = &parsed[index];
        if let RawKind::Control(control_key) = &current.kind
            && control_key == "Ctrl+A"
            && let Some(next) = parsed.get(index + 1)
            && let RawKind::Key(second_key) = &next.kind
            && (next.start_seconds - current.start_seconds) <= chord_gap_seconds
        {
            events.push(KeyEvent {
                start_seconds: current.start_seconds,
                end_seconds: next.end_seconds,
                kind: EventKind::Chord,
                keys: vec!["Ctrl+A".to_owned(), second_key.clone()],
                text: String::new(),
            });
            index += 2;
            continue;
        }

        match &current.kind {
            RawKind::Control(key) | RawKind::Key(key) => {
                events.push(KeyEvent {
                    start_seconds: current.start_seconds,
                    end_seconds: current.end_seconds,
                    kind: EventKind::Key,
                    keys: vec![key.clone()],
                    text: key.clone(),
                });
            }
            RawKind::Typed(text) => {
                events.push(KeyEvent {
                    start_seconds: current.start_seconds,
                    end_seconds: current.end_seconds,
                    kind: EventKind::Typed,
                    keys: Vec::new(),
                    text: text.clone(),
                });
            }
        }
        index += 1;
    }

    events
}

fn parse_arrow_key(trimmed: &str) -> Option<&'static str> {
    let first = trimmed.split_whitespace().next()?;
    match first {
        "Up" => Some("↑"),
        "Down" => Some("↓"),
        "Left" => Some("←"),
        "Right" => Some("→"),
        _ => None,
    }
}

/// Coalesces consecutive identical single keys (`j`, `j` -> `j ×2`) up to `timestamp_seconds`.
pub fn coalesce_until(events: &[KeyEvent], timestamp_seconds: f64) -> Vec<CoalescedEvent> {
    let mut grouped: Vec<CoalescedEvent> = Vec::new();
    for event in events {
        if event.start_seconds > timestamp_seconds {
            break;
        }
        let label = event.trail_label(timestamp_seconds);
        if event.kind == EventKind::Key
            && let Some(previous) = grouped.last_mut()
            && previous.kind == EventKind::Key
            && previous.trail_label == label
        {
            previous.repeat_count += 1;
            previous.latest = event.clone();
        } else {
            grouped.push(CoalescedEvent {
                kind: event.kind,
                trail_label: label,
                repeat_count: 1,
                latest: event.clone(),
            });
        }
    }
    grouped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_ctrl_a_prefix_chords_and_classifies_vim_counts() {
        let logs = vec![
            (0.0, "Sleep 500ms".to_owned()),
            (0.5, "Ctrl A".to_owned()),
            (0.65, "Type t".to_owned()),
            (1.2, "Type 9k".to_owned()),
            (1.5, "Type j".to_owned()),
            (1.8, "Type j".to_owned()),
            (2.2, "Type cache".to_owned()),
            (2.6, "Sleep 1s".to_owned()),
        ];
        let events = parse_vhs_log(&logs, 3.6, 3.6);
        assert_eq!(events.len(), 5);
        assert_eq!(events[0].kind, EventKind::Chord);
        assert_eq!(events[0].keys, vec!["Ctrl+A", "t"]);
        assert_eq!(events[1].kind, EventKind::Key);
        assert_eq!(events[1].keys, vec!["9k"]);
        assert_eq!(events[4].kind, EventKind::Typed);
        assert_eq!(events[4].text, "cache");

        let coalesced = coalesce_until(&events, 3.0);
        assert_eq!(coalesced.len(), 4);
        assert_eq!(coalesced[0].trail_label, "Ctrl+A t");
        assert_eq!(coalesced[2].trail_label, "j");
        assert_eq!(coalesced[2].repeat_count, 2);
        assert_eq!(coalesced[3].trail_label, "\"cache\"");
    }
}
