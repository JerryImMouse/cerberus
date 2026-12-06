use std::{sync::atomic::Ordering, time::Duration};

use super::Inner;
use crate::{config::EventKind, notify::Event};

// a crash loop is reported this many times, then muted until it recovers
const MUTE_AFTER: u32 = 3;

impl Inner {
    pub(super) fn notify(&self, kind: EventKind, text: String, output: Option<String>) {
        self.notifier.send(Event {
            kind,
            server: self.key.clone(),
            name: self.server().name.clone(),
            text,
            output,
        });
    }

    pub(super) fn notify_failure(&self, kind: EventKind, text: String, output: Option<String>) {
        let failures = self.alerted.fetch_add(1, Ordering::Relaxed) + 1;
        if failures > MUTE_AFTER {
            return;
        }
        let text = if failures == MUTE_AFTER {
            format!("{text}\nFailed {failures} times in a row; muting until it recovers.")
        } else {
            text
        };
        self.notify(kind, text, output);
    }

    // called while a run has been up for healthy_after_secs
    pub(super) fn notify_healthy(&self, uptime: Duration) {
        let failures = self.alerted.swap(0, Ordering::Relaxed);
        if failures > 0 {
            self.notify(
                EventKind::Recovered,
                format!(
                    "Up for {} after {failures} failure(s) in a row.",
                    human(uptime)
                ),
                None,
            );
        }
    }
}

pub(super) fn human(d: Duration) -> String {
    let s = d.as_secs();
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn durations_read_like_a_person_wrote_them() {
        let h = |s| human(Duration::from_secs(s));
        assert_eq!(
            [h(0), h(59), h(61), h(3600), h(3725)],
            ["0s", "59s", "1m 1s", "1h 0m", "1h 2m"]
        );
    }
}
