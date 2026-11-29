//! Keep-raw policy for user-attached images in durable conversation history.
//!
//! After a turn that attached images, older `ContentPart::Image` entries are
//! replaced with their already-rendered description text (or a short
//! placeholder). Token estimates then count description bytes/4 and charge
//! [`supercharge_token_estimation::IMAGE_TOKEN_ESTIMATE`] only for remaining
//! raw image parts.

use std::collections::HashSet;

use supercharge_sampling_types::{ContentPart, ConversationItem};

/// How many user-attached images stay as raw `ContentPart::Image` parts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeepRawImages {
    /// Keep every image on the latest user turn that attached images; if that
    /// turn is no longer the last user item, keep only the single most recently
    /// attached image.
    #[default]
    Latest,
    /// Leave every user image part in place.
    All,
    /// Replace every user image part with description text or a placeholder.
    None,
}

/// Stamped when an older image cannot be described and has no envelope in text.
pub const IMAGE_DESCRIPTION_UNAVAILABLE: &str = "[image: description unavailable]";

/// Appended to a tool result whose images the keep-raw policy removed. Tool results
/// carry no description envelope, and an unexplained disappearance makes the model
/// reason about an image it can no longer see.
pub const TOOL_IMAGE_UNAVAILABLE: &str = "[Tool-result image removed: it is no longer visible. Do not describe or reason \
     about its contents from memory; re-run the tool if you need it again.]";

/// Result of applying [`apply_keep_raw_user_images`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeepRawRewriteStats {
    /// Image parts replaced with text (or dropped because a description envelope
    /// was already present).
    pub replaced: usize,
    /// Image parts still present after the rewrite.
    pub remaining_raw: usize,
}

/// True when any text part already carries an `<image_description>` envelope.
pub fn user_item_has_image_description(parts: &[ContentPart]) -> bool {
    parts.iter().any(|part| match part {
        ContentPart::Text { text } => text.contains("<image_description>"),
        ContentPart::Image { .. } => false,
    })
}

fn last_user_index(conversation: &[ConversationItem]) -> Option<usize> {
    conversation
        .iter()
        .enumerate()
        .rev()
        .find(|(_, item)| matches!(item, ConversationItem::User(_)))
        .map(|(idx, _)| idx)
}

/// Every image part that carries bytes: user attachments and tool-result images.
/// Both are (item index, part index) within their item's own content vector.
fn image_locations(conversation: &[ConversationItem]) -> Vec<(usize, usize)> {
    let mut locations = Vec::new();
    for (item_idx, item) in conversation.iter().enumerate() {
        let parts: &[ContentPart] = match item {
            ConversationItem::User(user) => &user.content,
            ConversationItem::ToolResult(result) => &result.images,
            _ => continue,
        };
        for (part_idx, part) in parts.iter().enumerate() {
            if matches!(part, ContentPart::Image { .. }) {
                locations.push((item_idx, part_idx));
            }
        }
    }
    locations
}

fn keep_set(conversation: &[ConversationItem], keep: KeepRawImages) -> HashSet<(usize, usize)> {
    let locations = image_locations(conversation);
    match keep {
        KeepRawImages::All => locations.into_iter().collect(),
        KeepRawImages::None => HashSet::new(),
        KeepRawImages::Latest => {
            let Some(last_loc) = locations.last().copied() else {
                return HashSet::new();
            };
            let last_user = last_user_index(conversation);
            if last_user == Some(last_loc.0) {
                locations
                    .into_iter()
                    .filter(|(item_idx, _)| *item_idx == last_loc.0)
                    .collect()
            } else {
                HashSet::from([last_loc])
            }
        }
    }
}

/// One tool-result image scheduled to be replaced by text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingToolImageDrop {
    /// Index of the `ConversationItem::ToolResult` in the conversation.
    pub item: usize,
    /// Index within that result's `images` vector.
    pub part: usize,
    /// The image URL, so the caller can fetch/describe the exact bytes.
    pub url: String,
}

/// Tool-result images the `keep` policy would drop. The caller describes these
/// (a model call, so only the caller owns a describe client) and hands the texts to
/// [`replace_tool_images_with_text`]. Mirrors the user-image policy: the same
/// keep-set decides what survives.
pub fn plan_tool_image_drops(
    conversation: &[ConversationItem],
    keep: KeepRawImages,
) -> Vec<PendingToolImageDrop> {
    if matches!(keep, KeepRawImages::All) {
        return Vec::new();
    }
    let keep_locations = keep_set(conversation, keep);
    let mut planned = Vec::new();
    for (item_idx, item) in conversation.iter().enumerate() {
        let ConversationItem::ToolResult(result) = item else {
            continue;
        };
        for (part_idx, part) in result.images.iter().enumerate() {
            let ContentPart::Image { url } = part else {
                continue;
            };
            if !keep_locations.contains(&(item_idx, part_idx)) {
                planned.push(PendingToolImageDrop {
                    item: item_idx,
                    part: part_idx,
                    url: url.as_ref().to_owned(),
                });
            }
        }
    }
    planned
}

/// Replace scheduled tool-result images with `descriptions` when present, else the
/// fixed note. Returns how many image parts were converted to text.
pub fn replace_tool_images_with_text(
    conversation: &mut [ConversationItem],
    drops: &[PendingToolImageDrop],
    mut description_for: impl FnMut(&PendingToolImageDrop) -> Option<String>,
) -> usize {
    let mut replaced = 0;
    // Group by item so each result's content is touched once.
    for (item_idx, item) in conversation.iter_mut().enumerate() {
        let ConversationItem::ToolResult(result) = item else {
            continue;
        };
        let mut texts: Vec<String> = Vec::new();
        let mut drop_parts: Vec<usize> = Vec::new();
        for drop in drops.iter().filter(|d| d.item == item_idx) {
            let text = description_for(drop);
            texts.push(text.unwrap_or_else(|| TOOL_IMAGE_UNAVAILABLE.to_owned()));
            drop_parts.push(drop.part);
        }
        if drop_parts.is_empty() {
            continue;
        }
        drop_parts.sort_unstable();
        for part_idx in drop_parts.iter().rev() {
            if *part_idx < result.images.len() {
                result.images.remove(*part_idx);
                replaced += 1;
            }
        }
        for text in texts {
            let content = result.content.as_ref();
            result.content = std::sync::Arc::<str>::from(if content.is_empty() {
                text
            } else {
                format!("{content}\n\n{text}")
            });
        }
    }
    replaced
}

/// Replace older user image parts according to `keep`. Item count and order are
/// unchanged. Returns how many image parts were replaced and how many remain.
/// Tool-result images follow the same policy: they carry no description envelope,
/// so a dropped one leaves `TOOL_IMAGE_UNAVAILABLE` in the result content
/// instead of a silent disappearance. Callers that can describe images should use
/// [`plan_tool_image_drops`] + [`replace_tool_images_with_text`] first, so those
/// results keep their meaning as text.
pub fn apply_keep_raw_user_images(
    conversation: &mut [ConversationItem],
    keep: KeepRawImages,
) -> KeepRawRewriteStats {
    if matches!(keep, KeepRawImages::All) {
        let remaining_raw = image_locations(conversation).len();
        return KeepRawRewriteStats {
            replaced: 0,
            remaining_raw,
        };
    }
    let keep_locations = keep_set(conversation, keep);
    let mut replaced = 0;
    let mut remaining_raw = 0;
    for (item_idx, item) in conversation.iter_mut().enumerate() {
        let ConversationItem::User(user) = item else {
            continue;
        };
        let has_description = user_item_has_image_description(&user.content);
        let mut next = Vec::with_capacity(user.content.len());
        for (part_idx, part) in user.content.iter().cloned().enumerate() {
            match part {
                ContentPart::Image { .. } if keep_locations.contains(&(item_idx, part_idx)) => {
                    remaining_raw += 1;
                    next.push(part);
                }
                ContentPart::Image { .. } => {
                    replaced += 1;
                    if !has_description {
                        next.push(ContentPart::Text {
                            text: std::sync::Arc::<str>::from(IMAGE_DESCRIPTION_UNAVAILABLE),
                        });
                    }
                }
                other => next.push(other),
            }
        }
        user.content = next;
    }
    // Tool results carry images too (`read_file` on a PNG/PDF, desktop observations,
    // base64 extracted from tool output). They follow the same policy, but they have
    // no description envelope of their own, so the omission is recorded in the result
    // content: a silently vanished image otherwise invites confident hallucination.
    for (item_idx, item) in conversation.iter_mut().enumerate() {
        let ConversationItem::ToolResult(result) = item else {
            continue;
        };
        let dropped = result
            .images
            .iter()
            .enumerate()
            .filter(|(part_idx, part)| {
                matches!(part, ContentPart::Image { .. })
                    && !keep_locations.contains(&(item_idx, *part_idx))
            })
            .count();
        if dropped == 0 {
            remaining_raw += result.images.len();
            continue;
        }
        result
            .images
            .retain(|part| !matches!(part, ContentPart::Image { .. }));
        replaced += dropped;
        let content = result.content.as_ref();
        result.content = std::sync::Arc::<str>::from(if content.is_empty() {
            TOOL_IMAGE_UNAVAILABLE.to_string()
        } else if content.contains(TOOL_IMAGE_UNAVAILABLE) {
            content.to_string()
        } else {
            format!("{content}\n\n{TOOL_IMAGE_UNAVAILABLE}")
        });
    }
    KeepRawRewriteStats {
        replaced,
        remaining_raw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supercharge_sampling_types::conversation::UserItem;
    use supercharge_token_estimation::{IMAGE_TOKEN_ESTIMATE, estimate_tokens};

    fn img(url: &str) -> ContentPart {
        ContentPart::Image { url: url.into() }
    }

    fn text(s: &str) -> ContentPart {
        ContentPart::Text { text: s.into() }
    }

    fn user_with(parts: Vec<ContentPart>) -> ConversationItem {
        ConversationItem::User(UserItem {
            content: parts,
            ..Default::default()
        })
    }

    fn raw_urls(item: &ConversationItem) -> Vec<&str> {
        match item {
            ConversationItem::User(u) => u
                .content
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Image { url } => Some(url.as_ref()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn at<'a>(conv: &'a [ConversationItem], i: usize) -> &'a ConversationItem {
        conv.get(i).expect("index")
    }

    #[test]
    fn latest_keeps_all_images_on_current_turn() {
        let mut conv = vec![user_with(vec![
            text("look"),
            img("data:image/png;base64,AAA"),
            img("data:image/png;base64,BBB"),
        ])];
        let stats = apply_keep_raw_user_images(&mut conv, KeepRawImages::Latest);
        assert_eq!(stats.replaced, 0);
        assert_eq!(stats.remaining_raw, 2);
        assert_eq!(raw_urls(at(&conv, 0)).len(), 2);
    }

    #[test]
    fn latest_strips_older_turn_when_new_image_arrives() {
        let desc = "<image_description>\nold shot\n</image_description>";
        let mut conv = vec![
            user_with(vec![text(desc), img("data:image/png;base64,OLD")]),
            ConversationItem::assistant("ok"),
            user_with(vec![text("newer"), img("data:image/png;base64,NEW")]),
        ];
        let stats = apply_keep_raw_user_images(&mut conv, KeepRawImages::Latest);
        assert_eq!(stats.replaced, 1);
        assert_eq!(stats.remaining_raw, 1);
        assert!(raw_urls(at(&conv, 0)).is_empty());
        assert_eq!(raw_urls(at(&conv, 2)), vec!["data:image/png;base64,NEW"]);
        assert!(at(&conv, 0).text_content().contains("old shot"));
    }

    #[test]
    fn latest_keeps_only_last_image_after_text_followup() {
        let mut conv = vec![
            user_with(vec![
                text("<image_description>\na\n</image_description>"),
                img("data:image/png;base64,A"),
                img("data:image/png;base64,B"),
            ]),
            ConversationItem::assistant("ok"),
            user_with(vec![text("what about the second one")]),
        ];
        let stats = apply_keep_raw_user_images(&mut conv, KeepRawImages::Latest);
        assert_eq!(stats.replaced, 1);
        assert_eq!(stats.remaining_raw, 1);
        assert_eq!(raw_urls(at(&conv, 0)), vec!["data:image/png;base64,B"]);
    }

    #[test]
    fn keep_all_leaves_both_raw() {
        let mut conv = vec![
            user_with(vec![img("data:image/png;base64,A")]),
            user_with(vec![img("data:image/png;base64,B")]),
        ];
        let stats = apply_keep_raw_user_images(&mut conv, KeepRawImages::All);
        assert_eq!(stats.replaced, 0);
        assert_eq!(stats.remaining_raw, 2);
        assert_eq!(raw_urls(at(&conv, 0)).len(), 1);
        assert_eq!(raw_urls(at(&conv, 1)).len(), 1);
    }

    #[test]
    fn keep_none_strips_all_and_uses_placeholder_without_description() {
        let mut conv = vec![user_with(vec![text("see"), img("data:image/png;base64,A")])];
        let stats = apply_keep_raw_user_images(&mut conv, KeepRawImages::None);
        assert_eq!(stats.replaced, 1);
        assert_eq!(stats.remaining_raw, 0);
        assert!(
            at(&conv, 0)
                .text_content()
                .contains(IMAGE_DESCRIPTION_UNAVAILABLE)
        );
        assert!(raw_urls(at(&conv, 0)).is_empty());
    }

    /// A tool result's images obey the same keep-raw policy as user attachments.
    /// With `None`, the image is dropped and the result says so instead of going silent.
    #[test]
    fn tool_result_images_follow_keep_none() {
        let mut conv = vec![ConversationItem::tool_result_with_images(
            "call-1",
            "Read image file: /tmp/shot.png",
            vec![img("data:image/png;base64,TOOL")],
        )];
        let stats = apply_keep_raw_user_images(&mut conv, KeepRawImages::None);
        assert_eq!(stats.replaced, 1);
        assert_eq!(stats.remaining_raw, 0);
        let ConversationItem::ToolResult(t) = at(&conv, 0) else {
            panic!("expected a tool result")
        };
        assert!(t.images.is_empty(), "tool image must be dropped");
        assert!(
            t.content.contains(TOOL_IMAGE_UNAVAILABLE),
            "the model must be told the image is gone: {}",
            t.content
        );
        assert!(
            t.content.contains("Read image file"),
            "original text is kept"
        );
    }

    /// A tool result on the live turn keeps its image under `Latest`, like a user
    /// attachment on the last user turn: the model still needs to see what it just read.
    #[test]
    fn tool_result_images_kept_on_latest_turn() {
        let mut conv = vec![
            ConversationItem::User(UserItem {
                content: vec![text("<image_description>\nold\n</image_description>")],
                ..Default::default()
            }),
            ConversationItem::assistant("ok"),
            ConversationItem::tool_result_with_images(
                "call-1",
                "Read image file: /tmp/shot.png",
                vec![img("data:image/png;base64,TOOL")],
            ),
        ];
        let stats = apply_keep_raw_user_images(&mut conv, KeepRawImages::Latest);
        assert_eq!(stats.remaining_raw, 1);
        let ConversationItem::ToolResult(t) = at(&conv, 2) else {
            panic!("expected a tool result")
        };
        assert_eq!(t.images.len(), 1);
        assert!(!t.content.contains(TOOL_IMAGE_UNAVAILABLE));
    }

    /// `All` never touches tool-result images either.
    #[test]
    fn tool_result_images_kept_under_keep_all() {
        let mut conv = vec![ConversationItem::tool_result_with_images(
            "call-1",
            "Read image file: /tmp/shot.png",
            vec![img("data:image/png;base64,TOOL")],
        )];
        let stats = apply_keep_raw_user_images(&mut conv, KeepRawImages::All);
        assert_eq!(stats.replaced, 0);
        assert_eq!(stats.remaining_raw, 1);
        let ConversationItem::ToolResult(t) = at(&conv, 0) else {
            panic!("expected a tool result")
        };
        assert_eq!(t.images.len(), 1);
    }

    /// The note is stamped once, however many times the rewrite runs.
    #[test]
    fn tool_result_image_note_is_not_duplicated() {
        let mut conv = vec![ConversationItem::tool_result_with_images(
            "call-1",
            "Read image file: /tmp/shot.png",
            vec![
                img("data:image/png;base64,A"),
                img("data:image/png;base64,B"),
            ],
        )];
        let first = apply_keep_raw_user_images(&mut conv, KeepRawImages::None);
        assert_eq!(first.replaced, 2);
        let second = apply_keep_raw_user_images(&mut conv, KeepRawImages::None);
        assert_eq!(second.replaced, 0, "nothing left to strip");
        let ConversationItem::ToolResult(t) = at(&conv, 0) else {
            panic!("expected a tool result")
        };
        assert_eq!(
            t.content.matches(TOOL_IMAGE_UNAVAILABLE).count(),
            1,
            "the note must appear exactly once: {}",
            t.content
        );
    }

    /// Token estimates must drop the image charge for tool images too, or the
    /// compaction trigger over-counts forever after a strip.
    #[test]
    fn token_estimate_drops_tool_image_charge_after_strip() {
        let mut conv = vec![ConversationItem::tool_result_with_images(
            "call-1",
            "Read image file: /tmp/shot.png",
            vec![img("data:image/png;base64,TOOL")],
        )];
        let before = crate::estimate_conversation_tokens(&conv);
        apply_keep_raw_user_images(&mut conv, KeepRawImages::None);
        let after = crate::estimate_conversation_tokens(&conv);
        assert!(
            before >= IMAGE_TOKEN_ESTIMATE,
            "tool images must carry an image charge before the strip"
        );
        assert!(
            after < before,
            "the charge must drop once the image is gone: {before} -> {after}"
        );
    }

    /// A tool image the policy drops is replaced by its description when the caller
    /// could describe it, so the model keeps what it saw instead of losing it.
    #[test]
    fn tool_image_replaced_by_description_when_available() {
        let mut conv = vec![
            ConversationItem::tool_result_with_images(
                "call-1",
                "Read image file: /tmp/shot.png",
                vec![img("data:image/png;base64,TOOL")],
            ),
            ConversationItem::assistant("ok"),
            ConversationItem::User(UserItem {
                content: vec![text("next")],
                ..Default::default()
            }),
        ];
        let drops = plan_tool_image_drops(&conv, KeepRawImages::None);
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].item, 0);
        let replaced = replace_tool_images_with_text(&mut conv, &drops, |_| {
            Some("[Image content] a green square".to_owned())
        });
        assert_eq!(replaced, 1);
        let ConversationItem::ToolResult(t) = at(&conv, 0) else {
            panic!("expected a tool result")
        };
        assert!(t.images.is_empty());
        assert!(t.content.contains("[Image content] a green square"));
        assert!(!t.content.contains(TOOL_IMAGE_UNAVAILABLE));
    }

    /// No description available: the plain removal note is used, never silence.
    #[test]
    fn tool_image_falls_back_to_note_without_description() {
        let mut conv = vec![
            ConversationItem::tool_result_with_images(
                "call-1",
                "Read image file: /tmp/shot.png",
                vec![img("data:image/png;base64,TOOL")],
            ),
            ConversationItem::assistant("ok"),
            ConversationItem::User(UserItem {
                content: vec![text("next")],
                ..Default::default()
            }),
        ];
        let drops = plan_tool_image_drops(&conv, KeepRawImages::None);
        let replaced = replace_tool_images_with_text(&mut conv, &drops, |_| None);
        assert_eq!(replaced, 1);
        let ConversationItem::ToolResult(t) = at(&conv, 0) else {
            panic!("expected a tool result")
        };
        assert!(t.content.contains(TOOL_IMAGE_UNAVAILABLE));
    }

    /// `All` plans nothing: the caller must not spend describe calls it will not use.
    #[test]
    fn keep_all_plans_no_tool_drops() {
        let conv = vec![ConversationItem::tool_result_with_images(
            "call-1",
            "Read image file: /tmp/shot.png",
            vec![img("data:image/png;base64,TOOL")],
        )];
        assert!(plan_tool_image_drops(&conv, KeepRawImages::All).is_empty());
    }

    /// Planning and replacing never strands a surviving image: the newest one on the
    /// live turn is not in the drop list.
    #[test]
    fn plan_spares_the_newest_tool_image() {
        let mut conv = vec![
            ConversationItem::tool_result_with_images(
                "call-1",
                "old read",
                vec![img("data:image/png;base64,OLD")],
            ),
            ConversationItem::assistant("ok"),
            ConversationItem::tool_result_with_images(
                "call-2",
                "new read",
                vec![img("data:image/png;base64,NEW")],
            ),
            ConversationItem::assistant("ok"),
            ConversationItem::User(UserItem {
                content: vec![text("follow up")],
                ..Default::default()
            }),
        ];
        let drops = plan_tool_image_drops(&conv, KeepRawImages::Latest);
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].item, 0, "only the older result is dropped");
        replace_tool_images_with_text(&mut conv, &drops, |_| None);
        let ConversationItem::ToolResult(new) = at(&conv, 2) else {
            panic!("expected a tool result")
        };
        assert_eq!(new.images.len(), 1, "the newest image survives");
    }

    #[test]
    fn token_estimate_drops_image_charge_for_replaced_parts() {
        let desc =
            "<image_description>\na described screenshot of a terminal\n</image_description>";
        let mut conv = vec![
            user_with(vec![text(desc), img("data:image/png;base64,OLD")]),
            user_with(vec![text("next"), img("data:image/png;base64,NEW")]),
        ];
        let before = crate::estimate_conversation_tokens(&conv);
        apply_keep_raw_user_images(&mut conv, KeepRawImages::Latest);
        let after = crate::estimate_conversation_tokens(&conv);
        assert!(before >= IMAGE_TOKEN_ESTIMATE * 2);
        assert_eq!(
            after,
            estimate_tokens(desc) + estimate_tokens("next") + IMAGE_TOKEN_ESTIMATE
        );
        assert!(after < before);
    }
}
