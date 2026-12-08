use super::Event;
use crate::config::EventKind;

const DISCORD_LIMIT: usize = 2000;
const TELEGRAM_LIMIT: usize = 4096;

fn headline(event: &Event) -> String {
    let who = if event.name == event.server {
        event.server.clone()
    } else {
        format!("{} ({})", event.name, event.server)
    };
    let (icon, what) = match event.kind {
        EventKind::Crashed => ("🔴", "crashed"),
        EventKind::HeartbeatLost => ("🔴", "stopped responding"),
        EventKind::StartFailed => ("🔴", "failed to start"),
        EventKind::UpdateFailed => ("🟠", "update failed"),
        EventKind::RolledBack => ("↩️", "rolled back"),
        EventKind::UpdateInstalled => ("🟢", "updated"),
        EventKind::Recovered => ("🟢", "is back up"),
    };
    format!("{icon} {who} {what}")
}

// the newest lines that fit in `budget` chars, oldest first
fn tail_within(lines: &[String], budget: usize) -> String {
    let mut kept = Vec::new();
    let mut used = 0;
    for line in lines.iter().rev() {
        let cost = line.chars().count() + 1;
        if used + cost > budget {
            break;
        }
        used += cost;
        kept.push(line.as_str());
    }
    kept.reverse();
    kept.join("\n")
}

pub(super) fn discord(event: &Event) -> String {
    let mut text = format!("**{}**\n{}", headline(event), event.text);
    if let Some(output) = &event.output {
        // a ``` in the output would close the code block early
        let lines: Vec<String> = output
            .lines()
            .map(|l| l.replace("```", "`\u{200b}``"))
            .collect();
        let budget = DISCORD_LIMIT.saturating_sub(text.chars().count() + "\n```\n\n```".len());
        let tail = tail_within(&lines, budget);
        if !tail.is_empty() {
            text = format!("{text}\n```\n{tail}\n```");
        }
    }
    truncate(text, DISCORD_LIMIT)
}

pub(super) fn telegram(event: &Event) -> String {
    let mut text = format!("<b>{}</b>\n{}", html(&headline(event)), html(&event.text));
    if let Some(output) = &event.output {
        let lines: Vec<String> = output.lines().map(html).collect();
        let budget = TELEGRAM_LIMIT.saturating_sub(text.chars().count() + "\n<pre></pre>".len());
        let tail = tail_within(&lines, budget);
        if !tail.is_empty() {
            text = format!("{text}\n<pre>{tail}</pre>");
        }
    }
    truncate_html(text, TELEGRAM_LIMIT)
}

// Telegram rejects the whole message over a broken entity, so a cut that
// lands inside one like `&amp;` drops what's left of it
fn truncate_html(text: String, limit: usize) -> String {
    let mut text = truncate(text, limit);
    if let Some(amp) = text.rfind('&')
        && !text[amp..].contains(';')
    {
        text.truncate(amp);
    }
    text
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn truncate(text: String, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => text[..cut].to_string(),
        None => text,
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn crash(output: &str) -> Event {
        Event {
            kind: EventKind::Crashed,
            server: "main".into(),
            name: "Main <RU>".into(),
            text: "exit status: 134 after 5m".into(),
            output: Some(output.into()),
        }
    }

    #[test]
    fn discord_keeps_the_newest_output_within_its_limit() {
        let output: Vec<String> = (1..=500).map(|i| format!("line {i}")).collect();
        let text = discord(&crash(&output.join("\n")));
        assert!(text.chars().count() <= DISCORD_LIMIT);
        assert!(text.starts_with("**🔴 Main <RU> (main) crashed**\nexit status: 134"));
        assert!(text.ends_with("line 499\nline 500\n```"), "{text}");
        assert!(!text.contains("line 1\n"));
    }

    #[test]
    fn discord_output_cannot_close_the_code_block() {
        let text = discord(&crash("```\n@everyone"));
        assert_eq!(text.matches("```").count(), 2, "{text}");
    }

    #[test]
    fn telegram_escapes_html_and_keeps_its_limit() {
        let text = telegram(&crash("at <Module>.Main() & more"));
        assert!(
            text.contains("<b>🔴 Main &lt;RU&gt; (main) crashed</b>"),
            "{text}"
        );
        assert!(
            text.contains("<pre>at &lt;Module&gt;.Main() &amp; more</pre>"),
            "{text}"
        );

        let long = "x".repeat(10_000);
        assert!(telegram(&crash(&long)).chars().count() <= TELEGRAM_LIMIT);
    }

    #[test]
    fn telegram_never_cuts_an_entity_in_half() {
        // a text so long that the message is cut, landing somewhere in an `&amp;`
        for shift in 0..5 {
            let mut event = crash("");
            event.text = format!("{}{}", "x".repeat(shift), "&".repeat(5000));
            let text = telegram(&event);
            assert!(text.chars().count() <= TELEGRAM_LIMIT);
            let tail = &text[text.rfind('&').unwrap()..];
            assert_eq!(tail, "&amp;", "cut at shift {shift}: ...{tail}");
        }
    }
}
