use anyhow::{bail, Result};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct ScheduledTask {
    pub id: usize,
    pub prompt: String,
    pub interval: Duration,
    pub recurring: bool,
    pub next_run: Instant,
    pub runs_completed: usize,
}

#[derive(Debug, Default)]
pub struct Scheduler {
    tasks: Vec<ScheduledTask>,
    next_id: usize,
}

/// Parse a human-friendly schedule specification:
/// - `30s check status` (one-shot in 30 seconds)
/// - `15m summarize diffs` (one-shot in 15 minutes)
/// - `every 2h run pytest and fix failures` (recurring every 2 hours)
pub fn parse_schedule_spec(raw: &str) -> Result<(Duration, bool, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Usage: /schedule [every] <10s|5m|2h|1d> <prompt>");
    }

    let (recurring, rest) = if let Some(after) = trimmed.strip_prefix("every ") {
        (true, after.trim())
    } else if let Some(after) = trimmed.strip_prefix("EVERY ") {
        (true, after.trim())
    } else {
        (false, trimmed)
    };

    let mut parts = rest.splitn(2, char::is_whitespace);
    let dur_token = parts.next().unwrap_or("").trim();
    let prompt = parts.next().unwrap_or("").trim().to_string();
    if prompt.is_empty() {
        bail!("Missing prompt. Example: /schedule 15m run tests");
    }

    let duration = parse_duration_token(dur_token)?;
    Ok((duration, recurring, prompt))
}

pub fn parse_duration_token(token: &str) -> Result<Duration> {
    let t = token.trim().to_lowercase();
    if t.len() < 2 {
        bail!("Invalid duration `{token}` (use e.g. 30s, 5m, 2h, 1d)");
    }
    let (num_str, unit) = t.split_at(t.len() - 1);
    let val: u64 = num_str
        .parse()
        .map_err(|_| anyhow::anyhow!("Invalid number in duration `{token}`"))?;
    if val == 0 {
        bail!("Duration must be greater than zero");
    }
    let secs = match unit {
        "s" => val,
        "m" => val.saturating_mul(60),
        "h" => val.saturating_mul(3600),
        "d" => val.saturating_mul(86400),
        _ => bail!("Unknown duration unit `{unit}` (use s, m, h, or d)"),
    };
    Ok(Duration::from_secs(secs))
}

pub fn format_duration_short(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        let m = secs / 60;
        let s = secs % 60;
        if s == 0 {
            format!("{m}m")
        } else {
            format!("{m}m{s}s")
        }
    } else {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{m}m")
        }
    }
}

impl Scheduler {
    pub fn add_at(
        &mut self,
        duration: Duration,
        recurring: bool,
        prompt: String,
        now: Instant,
    ) -> usize {
        self.next_id += 1;
        let id = self.next_id;
        self.tasks.push(ScheduledTask {
            id,
            prompt,
            interval: duration,
            recurring,
            next_run: now + duration,
            runs_completed: 0,
        });
        id
    }

    pub fn add(&mut self, duration: Duration, recurring: bool, prompt: String) -> usize {
        self.add_at(duration, recurring, prompt, Instant::now())
    }

    pub fn cancel(&mut self, id: usize) -> bool {
        let before = self.tasks.len();
        self.tasks.retain(|t| t.id != id);
        self.tasks.len() != before
    }

    pub fn clear(&mut self) -> usize {
        let n = self.tasks.len();
        self.tasks.clear();
        n
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub fn tasks(&self) -> &[ScheduledTask] {
        &self.tasks
    }

    /// Pop the next single due task at `now` (at most one per tick so prompts don't collide).
    pub fn take_due(&mut self, now: Instant) -> Option<(usize, String, bool)> {
        let idx = self.tasks.iter().position(|t| now >= t.next_run)?;
        let (id, prompt, recurring) = {
            let t = &mut self.tasks[idx];
            t.runs_completed += 1;
            if t.recurring {
                t.next_run = now + t.interval;
            }
            (t.id, t.prompt.clone(), t.recurring)
        };
        if !recurring {
            self.tasks.remove(idx);
        }
        Some((id, prompt, recurring))
    }

    pub fn summary_lines(&self, now: Instant) -> Vec<String> {
        self.tasks
            .iter()
            .map(|t| {
                let rem = t.next_run.saturating_duration_since(now);
                let kind = if t.recurring {
                    format!("every {}", format_duration_short(t.interval))
                } else {
                    "once".to_string()
                };
                format!(
                    "  #{} [{} · in {}] {}",
                    t.id,
                    kind,
                    format_duration_short(rem),
                    t.prompt
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_one_shot_and_recurring_specs() {
        let (d, rec, p) = parse_schedule_spec("30s check build").unwrap();
        assert_eq!(d, Duration::from_secs(30));
        assert!(!rec);
        assert_eq!(p, "check build");

        let (d, rec, p) = parse_schedule_spec("every 15m run pytest -q").unwrap();
        assert_eq!(d, Duration::from_secs(900));
        assert!(rec);
        assert_eq!(p, "run pytest -q");

        let (d, rec, p) = parse_schedule_spec("2h summarize logs").unwrap();
        assert_eq!(d, Duration::from_secs(7200));
        assert!(!rec);
        assert_eq!(p, "summarize logs");

        let (d, rec, _) = parse_schedule_spec("every 1d nightly check").unwrap();
        assert_eq!(d, Duration::from_secs(86400));
        assert!(rec);
    }

    #[test]
    fn rejects_invalid_schedule_specs() {
        assert!(parse_schedule_spec("").is_err());
        assert!(parse_schedule_spec("0m hello").is_err());
        assert!(parse_schedule_spec("5x hello").is_err());
        assert!(parse_schedule_spec("10m").is_err());
        assert!(parse_schedule_spec("every 10m   ").is_err());
    }

    #[test]
    fn fires_one_shot_and_reschedules_recurring_tasks() {
        let mut sched = Scheduler::default();
        let t0 = Instant::now();
        let id1 = sched.add_at(Duration::from_secs(10), false, "once".into(), t0);
        let id2 = sched.add_at(Duration::from_secs(20), true, "repeat".into(), t0);
        assert_eq!(sched.len(), 2);

        // Before due
        assert!(sched.take_due(t0 + Duration::from_secs(5)).is_none());

        // One-shot fires and is removed
        let fired1 = sched.take_due(t0 + Duration::from_secs(10)).unwrap();
        assert_eq!(fired1, (id1, "once".to_string(), false));
        assert_eq!(sched.len(), 1);

        // Recurring fires at t+20 and stays scheduled for t+40
        let fired2 = sched.take_due(t0 + Duration::from_secs(20)).unwrap();
        assert_eq!(fired2, (id2, "repeat".to_string(), true));
        assert_eq!(sched.len(), 1);
        assert!(sched.take_due(t0 + Duration::from_secs(30)).is_none());
        let fired3 = sched.take_due(t0 + Duration::from_secs(40)).unwrap();
        assert_eq!(fired3.0, id2);

        // Cancel & clear
        assert!(sched.cancel(id2));
        assert!(!sched.cancel(999));
        assert!(sched.is_empty());
    }

    #[test]
    fn formats_durations_cleanly() {
        assert_eq!(format_duration_short(Duration::from_secs(45)), "45s");
        assert_eq!(format_duration_short(Duration::from_secs(120)), "2m");
        assert_eq!(format_duration_short(Duration::from_secs(125)), "2m5s");
        assert_eq!(format_duration_short(Duration::from_secs(7200)), "2h");
        assert_eq!(format_duration_short(Duration::from_secs(5400)), "1h30m");
    }
}
