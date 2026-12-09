//! The Trigger / Action / Why shape of memory content.
//!
//! Memories are written as `Trigger: … Action: … Why: …`. Code that compares
//! or shortens content needs to know that shape: the labels are format, not
//! wording, and the Action is the part a reader must act on.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

static LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(trigger|action|why)\s*[:：]").expect("label pattern"));

const ELLIPSIS: char = '…';
/// Below this width there is no room to keep two parts apart.
const MIN_SPLIT_CHARS: usize = 24;

/// `text` with the structure labels replaced by spaces.
pub fn without_labels(text: &str) -> Cow<'_, str> {
    LABEL.replace_all(text, " ")
}

/// One content shortened for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    pub text: String,
    /// True when `text` leaves part of the content out.
    pub shortened: bool,
}

/// Fits `content` into `max_chars` characters on one line.
///
/// Content that is too long keeps the start of its Action: the text before
/// the Action label gets at most two fifths of the width, the Action gets the
/// rest, and the Why is left out. Cutting from the front instead would keep
/// when a memory applies and lose what it asks for. Content without an
/// Action label is cut at the end. Whatever is left out is marked with `…`.
pub fn digest(content: &str, max_chars: usize) -> Digest {
    let line = single_line(content);
    if char_len(&line) <= max_chars {
        return Digest {
            text: line,
            shortened: false,
        };
    }
    let labels = LABEL
        .captures_iter(&line)
        .map(|captures| {
            let label = captures.get(1).expect("label group").as_str();
            (
                label.to_ascii_lowercase(),
                captures.get(0).expect("label match").start(),
            )
        })
        .collect::<Vec<_>>();
    let action = labels
        .iter()
        .find(|(label, _)| label == "action")
        .map(|(_, start)| *start);
    let text = match action {
        Some(action) if max_chars >= MIN_SPLIT_CHARS => {
            let why = labels
                .iter()
                .find(|(label, start)| label == "why" && *start > action)
                .map_or(line.len(), |(_, start)| *start);
            let lead = line[..action].trim_end();
            let asked = line[action..why].trim_end();
            let lead = shorten(lead, (max_chars * 2 / 5).max(MIN_SPLIT_CHARS / 2));
            let separator = usize::from(!lead.is_empty());
            let asked = shorten_marked(asked, max_chars - char_len(&lead) - separator);
            if lead.is_empty() {
                asked
            } else {
                format!("{lead} {asked}")
            }
        }
        _ => shorten(&line, max_chars),
    };
    Digest {
        text,
        shortened: true,
    }
}

/// `text` on one line: control characters become spaces and runs of
/// whitespace collapse.
fn single_line(text: &str) -> String {
    let mut line = String::with_capacity(text.len());
    for word in text
        .split(|character: char| character.is_whitespace() || character.is_control())
        .filter(|word| !word.is_empty())
    {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    line
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

/// `text` cut to `max_chars`, ending in `…` when anything was cut.
fn shorten(text: &str, max_chars: usize) -> String {
    if char_len(text) <= max_chars {
        return text.to_string();
    }
    let kept = max_chars.saturating_sub(1);
    let mut shortened = text.chars().take(kept).collect::<String>();
    shortened.truncate(shortened.trim_end().len());
    if max_chars > 0 {
        shortened.push(ELLIPSIS);
    }
    shortened
}

/// Like [`shorten`], but always ends in `…`, because the caller left other
/// text out after this one.
fn shorten_marked(text: &str, max_chars: usize) -> String {
    if char_len(text) + 2 <= max_chars {
        return format!("{text} {ELLIPSIS}");
    }
    shorten(text, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = "Trigger: publishing a production release from the main branch after the checks pass. Action: require explicit approval from the release owner and record who approved it in the changelog. Why: a published release cannot be withdrawn from downstream mirrors.";

    #[test]
    fn content_that_fits_is_returned_whole_on_one_line() {
        let digest = digest(
            "Trigger: replies.\n\tAction:  omit emoji.\r\nWhy: preference.",
            80,
        );

        assert_eq!(
            digest.text,
            "Trigger: replies. Action: omit emoji. Why: preference."
        );
        assert!(!digest.shortened);
    }

    #[test]
    fn long_content_keeps_the_start_of_its_action() {
        for width in [240, 160, 100, 80, 48] {
            let digest = digest(RELEASE, width);

            assert!(digest.shortened, "width {width}");
            assert!(
                char_len(&digest.text) <= width,
                "width {width}: {}",
                digest.text
            );
            assert!(
                digest.text.contains("Action: require"),
                "width {width}: {}",
                digest.text
            );
            assert!(digest.text.starts_with("Trigger: publish"), "width {width}");
            assert!(digest.text.ends_with(ELLIPSIS), "width {width}");
            assert!(!digest.text.contains("Why:"), "width {width}");
        }
    }

    #[test]
    fn the_action_gets_the_width_a_short_trigger_does_not_use() {
        let content = "Trigger: commits. Action: use Conventional Commits with a scope and never add co-author trailers to the message body. Why: the changelog is generated from commit subjects.";
        let digest = digest(content, 100);

        assert!(
            digest
                .text
                .starts_with("Trigger: commits. Action: use Conventional Commits with a scope")
        );
        assert_eq!(char_len(&digest.text), 100);
    }

    #[test]
    fn dropping_only_the_reason_is_marked() {
        let content = "Trigger: commits. Action: use a scope. Why: the changelog is generated from commit subjects and nothing else.";
        let digest = digest(content, 60);

        assert_eq!(digest.text, "Trigger: commits. Action: use a scope. …");
        assert!(digest.shortened);
    }

    #[test]
    fn chinese_content_is_measured_in_characters() {
        let content = "Trigger: 建立或更新任何 GitHub Pull Request 的標題與內容時，包含草稿與正式版本。Action: 優先確認目標 repository 是否存在 pull request template，並依照其章節填寫。Why: 使用者明確要求。";
        let digest = digest(content, 80);

        assert!(char_len(&digest.text) <= 80);
        assert!(
            digest.text.contains("Action: 優先確認目標"),
            "{}",
            digest.text
        );
        assert!(digest.text.starts_with("Trigger: 建立或更新任何"));
    }

    #[test]
    fn content_without_an_action_is_cut_at_the_end() {
        let content =
            "release owner is alice and the backup owner is bob for every production deployment";
        let digest = digest(content, 30);

        assert_eq!(digest.text, "release owner is alice and th…");
        assert_eq!(char_len(&digest.text), 30);
        assert!(digest.shortened);
    }

    #[test]
    fn a_leading_action_uses_the_whole_width() {
        let content = "Action: verify the archive checksum before publication and stop when it differs. Why: it catches changed bytes.";
        let digest = digest(content, 50);

        assert!(
            digest
                .text
                .starts_with("Action: verify the archive checksum")
        );
        assert!(char_len(&digest.text) <= 50);
        assert!(digest.text.ends_with(ELLIPSIS));
    }

    #[test]
    fn widths_too_small_to_split_fall_back_to_a_plain_cut() {
        let digest = digest(RELEASE, 12);

        assert_eq!(digest.text, "Trigger: pu…");
    }

    #[test]
    fn labels_are_removed_for_comparison() {
        assert_eq!(
            without_labels("Trigger: a. ACTION： b. why : c."),
            "  a.   b.   c."
        );
        assert_eq!(without_labels("explain the trigger"), "explain the trigger");
    }
}
