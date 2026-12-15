//! Cache-aware byte budgeting for inline images on owned request histories.

use std::num::NonZeroU64;

use supercharge_sampling_types::{ContentPart, ConversationItem};

/// Replaces an inline image evicted to keep the request body under the proxy's 50 MB limit.
/// Phrased so the model treats the image as gone — a silent strip otherwise induces hallucination.
const IMAGE_COMPACT_PLACEHOLDER: &str = "[An earlier image was removed to keep the request within its size limit and is no longer visible. Do not describe or reason about its contents from memory; ask the user to re-share it if you need to see it again.]";

/// Appended to a tool result when any of its images are evicted. Tool-result
/// image arrays cannot carry model-visible text, so the omission belongs in the
/// result content itself.
const TOOL_IMAGE_COMPACT_NOTE: &str = "[One or more images from this tool result were removed to keep the request within its size limit and are no longer visible. Do not describe or reason about their contents from memory.]";

/// Hard request-body ceiling enforced by the inference proxy (nginx `proxy-body-size`).
/// Larger bodies are rejected with HTTP 413 or a connection reset. Inline image `data:` URLs dominate.
const MAX_REQUEST_BYTES: usize = 50 * 1024 * 1024;

/// Evict old images once the serialized body reaches this size (3 MB below the hard ceiling).
/// Headroom covers uncounted tool definitions and the request envelope.
/// Below the trigger every image stays so the KV-cache prefix remains byte-stable.
pub const IMAGE_COMPACT_TRIGGER_BYTES: usize = MAX_REQUEST_BYTES - 3 * 1024 * 1024;

/// Low-water mark that eviction reclaims down to once it fires (hysteresis).
/// Clearing only the trigger would re-cross and re-bust the KV cache every turn.
/// Dropping to half the hard limit rewrites the prefix once, then stays cache-warm.
pub const IMAGE_COMPACT_RECLAIM_TARGET_BYTES: usize = MAX_REQUEST_BYTES / 2;

// Hysteresis invariant: eviction is gated at the trigger but reclaims to a strictly lower mark.
// One batch eviction buys many cache-warm turns instead of re-busting the prompt cache every turn.
// Enforced at compile time so the two constants cannot drift together.
const _: () = assert!(IMAGE_COMPACT_RECLAIM_TARGET_BYTES < IMAGE_COMPACT_TRIGGER_BYTES);

const TRIGGER_HEADROOM_BYTES: usize = MAX_REQUEST_BYTES - IMAGE_COMPACT_TRIGGER_BYTES;

/// Below this cap the reclaim mark would meet the trigger, so smaller caps are raised to it.
const MIN_REQUEST_BYTES: usize = 4 * TRIGGER_HEADROOM_BYTES;

/// Trigger and reclaim target for a provider request-body cap.
/// `None` keeps the 50 MiB chat-completions default.
pub fn image_budget_limits(max_request_bytes: Option<NonZeroU64>) -> (usize, usize) {
    let Some(max_request_bytes) = max_request_bytes else {
        return (
            IMAGE_COMPACT_TRIGGER_BYTES,
            IMAGE_COMPACT_RECLAIM_TARGET_BYTES,
        );
    };
    let cap = usize::try_from(max_request_bytes.get())
        .unwrap_or(usize::MAX)
        .max(MIN_REQUEST_BYTES);
    (cap - TRIGGER_HEADROOM_BYTES, cap / 2)
}

/// An [`std::io::Write`] sink that counts bytes instead of storing them. Lets
/// us measure a `serde_json` encoding's length without allocating the full
/// (potentially tens-of-MB) output buffer.
#[derive(Default)]
struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Exact JSON-serialized byte length of any value, measured through a
/// [`ByteCounter`] so no encoded buffer is allocated. JSON quoting and string
/// escaping are captured precisely (not estimated from field lengths).
fn serialized_json_bytes<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    let mut counter = ByteCounter::default();
    if let Err(err) = serde_json::to_writer(&mut counter, value) {
        // Serializing in-memory state to a byte sink is infallible in
        // practice; if it ever fails, fall back to the bytes counted so far
        // (a lower bound) rather than forcing a needless compaction.
        tracing::warn!(%err, "failed to measure serialized size");
    }
    counter.0
}

fn inline_image_count(conversation: &[ConversationItem]) -> usize {
    conversation
        .iter()
        .map(|item| match item {
            ConversationItem::User(user) => user
                .content
                .iter()
                .filter(|part| matches!(part, ContentPart::Image { .. }))
                .count(),
            ConversationItem::ToolResult(tool_result) => tool_result
                .images
                .iter()
                .filter(|part| matches!(part, ContentPart::Image { .. }))
                .count(),
            ConversationItem::System(_)
            | ConversationItem::Assistant(_)
            | ConversationItem::BackendToolCall(_)
            | ConversationItem::Reasoning(_) => 0,
        })
        .sum()
}

/// Exact image-budget accounting for an owned request history.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageBudgetOutcome {
    /// Exact serialized conversation bytes before any eviction.
    pub body_bytes: usize,
    /// Exact serialized conversation bytes after all eviction mutations.
    pub body_bytes_after: usize,
    /// Number of user and tool-result images before eviction.
    pub inline_images: usize,
    /// Whether the pre-eviction body reached the configured trigger.
    pub needs_image_compaction: bool,
    /// Number of images evicted from the request history.
    pub evicted: usize,
}

/// Owned request history paired with its image-budget outcome.
#[derive(Clone, Debug)]
pub struct BudgetedConversation {
    /// Request history after any required image eviction.
    pub items: Vec<ConversationItem>,
    /// Byte and eviction accounting for the transformation.
    pub outcome: ImageBudgetOutcome,
}

/// Applies the trigger and reclaim target derived from `max_request_bytes`.
#[must_use]
pub fn apply_image_budget(
    items: Vec<ConversationItem>,
    max_request_bytes: Option<NonZeroU64>,
) -> BudgetedConversation {
    let (trigger_bytes, reclaim_target_bytes) = image_budget_limits(max_request_bytes);
    apply_image_budget_with_limits(items, trigger_bytes, reclaim_target_bytes)
}

/// Applies an explicit high-water trigger and low-water reclaim target.
/// Callers that add request fields outside the conversation can subtract those bytes from both limits.
#[must_use]
pub fn apply_image_budget_with_limits(
    mut items: Vec<ConversationItem>,
    trigger_bytes: usize,
    reclaim_target_bytes: usize,
) -> BudgetedConversation {
    let body_bytes = conversation_body_bytes(&items);
    let inline_images = inline_image_count(&items);
    let needs_image_compaction = body_bytes >= trigger_bytes;
    let mut evicted = 0;
    if needs_image_compaction && body_bytes > reclaim_target_bytes {
        evicted = evict_images_to_budget(&mut items, body_bytes, reclaim_target_bytes);
    }
    let body_bytes_after = if evicted == 0 {
        body_bytes
    } else {
        conversation_body_bytes(&items)
    };
    BudgetedConversation {
        items,
        outcome: ImageBudgetOutcome {
            body_bytes,
            body_bytes_after,
            inline_images,
            needs_image_compaction,
            evicted,
        },
    }
}

fn encoded_url_bytes(url: &str) -> usize {
    let Some((header, base64_tail)) = url.split_once(",") else {
        return serialized_json_bytes(url).saturating_sub(2);
    };
    if header.starts_with("data:") && header.ends_with(";base64") {
        serialized_json_bytes(header).saturating_sub(2) + 1 + base64_tail.len()
    } else {
        serialized_json_bytes(url).saturating_sub(2)
    }
}

const IMAGE_PART_FRAME_BYTES: usize = r#"{"type":"image","url":""}"#.len();

fn image_part_bytes(part: &ContentPart) -> usize {
    match part {
        ContentPart::Image { url } => IMAGE_PART_FRAME_BYTES + encoded_url_bytes(url),
        ContentPart::Text { .. } => unreachable!("image discovery must return only images"),
    }
}

/// Exact serialized size of the conversation body without scanning base64 image tails.
/// Blanks image URLs before serialization, then adds back each URL's exact escaped contribution.
/// For a base64 data URI, only the header is escape-scanned; the base64 tail cannot need JSON escaping.
fn conversation_body_bytes(conversation: &[ConversationItem]) -> usize {
    let mut blanked = conversation.to_vec();
    let mut image_url_bytes = 0usize;
    for item in &mut blanked {
        match item {
            ConversationItem::User(user) => {
                blank_image_urls(&mut user.content, &mut image_url_bytes);
            }
            ConversationItem::ToolResult(tool_result) => {
                blank_image_urls(&mut tool_result.images, &mut image_url_bytes);
            }
            ConversationItem::System(_)
            | ConversationItem::Assistant(_)
            | ConversationItem::BackendToolCall(_)
            | ConversationItem::Reasoning(_) => {}
        }
    }
    serialized_json_bytes(&blanked) + image_url_bytes
}

fn blank_image_urls(parts: &mut [ContentPart], image_url_bytes: &mut usize) {
    for part in parts {
        if let ContentPart::Image { url } = part {
            *image_url_bytes += encoded_url_bytes(url);
            *url = std::sync::Arc::<str>::from("");
        }
    }
}

#[derive(Clone, Copy)]
enum ImageLocation {
    User { item: usize, part: usize },
    ToolResult { item: usize },
}

fn evict_images_to_budget(
    conversation: &mut [ConversationItem],
    current_bytes: usize,
    target_bytes: usize,
) -> usize {
    let placeholder = ContentPart::Text {
        text: std::sync::Arc::<str>::from(IMAGE_COMPACT_PLACEHOLDER),
    };
    let placeholder_bytes = serialized_json_bytes(&placeholder);
    let tool_note_suffix = format!("\n\n{TOOL_IMAGE_COMPACT_NOTE}");
    let tool_note_bytes = serialized_json_bytes(&tool_note_suffix).saturating_sub(2);
    let mut images = Vec::new();
    for (item, conversation_item) in conversation.iter().enumerate() {
        match conversation_item {
            ConversationItem::User(user) => {
                for (part, content_part) in user.content.iter().enumerate() {
                    if let ContentPart::Image { .. } = content_part {
                        images.push((
                            ImageLocation::User { item, part },
                            image_part_bytes(content_part),
                        ));
                    }
                }
            }
            ConversationItem::ToolResult(tool_result) => {
                for content_part in &tool_result.images {
                    if let ContentPart::Image { .. } = content_part {
                        images.push((
                            ImageLocation::ToolResult { item },
                            image_part_bytes(content_part),
                        ));
                    }
                }
            }
            ConversationItem::System(_)
            | ConversationItem::Assistant(_)
            | ConversationItem::BackendToolCall(_)
            | ConversationItem::Reasoning(_) => {}
        }
    }

    let mut running = current_bytes;
    let mut evicted = 0;
    for (location, image_bytes) in images {
        if running <= target_bytes {
            break;
        }
        match location {
            ImageLocation::User { item, part } => {
                let Some(ConversationItem::User(user)) = conversation.get_mut(item) else {
                    continue;
                };
                let Some(slot) = user.content.get_mut(part) else {
                    continue;
                };
                *slot = placeholder.clone();
                running = running.saturating_sub(image_bytes.saturating_sub(placeholder_bytes));
            }
            ImageLocation::ToolResult { item } => {
                let Some(ConversationItem::ToolResult(tool_result)) = conversation.get_mut(item)
                else {
                    continue;
                };
                let image_index = tool_result
                    .images
                    .iter()
                    .position(|part| matches!(part, ContentPart::Image { .. }))
                    .unwrap_or_else(|| unreachable!("discovered tool image must remain present"));
                tool_result.images.remove(image_index);
                running = running
                    .saturating_sub(image_bytes + usize::from(!tool_result.images.is_empty()));
                if !tool_result.content.contains(TOOL_IMAGE_COMPACT_NOTE) {
                    tool_result.content =
                        format!("{}\n\n{TOOL_IMAGE_COMPACT_NOTE}", tool_result.content).into();
                    running = running.saturating_add(tool_note_bytes);
                }
            }
        }
        evicted += 1;
    }
    evicted
}

/// Default ceiling on inline images in one request. Models commonly reject requests
/// carrying more than 8 with a codeless 400 ("Total number of images exceeds the
/// maximum allowed of 8"), so the request history is trimmed well before that.
pub const DEFAULT_MAX_INLINE_IMAGES: usize = 5;

/// Process-wide ceiling used by request builders that have no session config in hand
/// (summarization/title side-calls). Session setup calls [`set_inline_image_cap`] from
/// `[images] max_per_request`; unset keeps [`DEFAULT_MAX_INLINE_IMAGES`].
static INLINE_IMAGE_CAP: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(DEFAULT_MAX_INLINE_IMAGES);

/// Set the process-wide inline-image ceiling for side-calls. `0` is ignored (it would
/// strip every image from every request).
pub fn set_inline_image_cap(max_images: usize) {
    if max_images > 0 {
        INLINE_IMAGE_CAP.store(max_images, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The configured ceiling, falling back to [`DEFAULT_MAX_INLINE_IMAGES`].
pub fn inline_image_cap() -> usize {
    INLINE_IMAGE_CAP.load(std::sync::atomic::Ordering::Relaxed)
}

/// One inline image that would fall off [`cap_inline_images`]. Oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineOverflow {
    pub item: usize,
    pub part: usize,
    pub url: String,
    /// `true` when the image sits on a tool result (a screenshot or `read_file`).
    pub tool_result: bool,
}

/// Images past `max_images`, oldest first. The newest `max_images` are omitted.
pub fn plan_inline_overflow(items: &[ConversationItem], max_images: usize) -> Vec<InlineOverflow> {
    let mut located = Vec::new();
    for (item_idx, item) in items.iter().enumerate() {
        let (parts, tool_result): (&[ContentPart], bool) = match item {
            ConversationItem::User(user) => (&user.content, false),
            ConversationItem::ToolResult(result) => (&result.images, true),
            _ => continue,
        };
        for (part_idx, part) in parts.iter().enumerate() {
            if let ContentPart::Image { url } = part {
                located.push(InlineOverflow {
                    item: item_idx,
                    part: part_idx,
                    url: url.as_ref().to_owned(),
                    tool_result,
                });
            }
        }
    }
    if located.len() <= max_images {
        return Vec::new();
    }
    let drop_count = located.len() - max_images;
    located.truncate(drop_count);
    located
}

/// Force the newest `max_images` inline images and evict the rest, before the request
/// is sent. Unlike [`apply_image_budget`] this is not size-triggered: it runs on every
/// request so a long tool-calling turn cannot accumulate past a model's cap mid-turn,
/// where no user-turn rewrite gets a chance to run.
///
/// Oldest images go first. User images become [`IMAGE_COMPACT_PLACEHOLDER`] (their
/// `<image_description>` envelope, if any, stays); tool-result images are dropped with
/// [`TOOL_IMAGE_COMPACT_NOTE`] appended to the result text. Returns how many were evicted.
#[must_use]
pub fn cap_inline_images(
    items: &mut [ConversationItem],
    max_images: usize,
) -> usize {
    let total = inline_image_count(items);
    if total <= max_images {
        return 0;
    }
    // Walk newest-first to pick survivors, then evict the rest. Conversation order is
    // the age order: later items (and later parts within an item) are newer.
    let mut remaining = max_images;
    let mut keep_parts: std::collections::HashMap<usize, std::collections::HashSet<usize>> =
        std::collections::HashMap::new();
    for (item_idx, item) in items.iter().enumerate().rev() {
        let parts: &[ContentPart] = match item {
            ConversationItem::User(user) => &user.content,
            ConversationItem::ToolResult(result) => &result.images,
            _ => continue,
        };
        for (part_idx, part) in parts.iter().enumerate().rev() {
            if !matches!(part, ContentPart::Image { .. }) {
                continue;
            }
            if remaining > 0 {
                keep_parts.entry(item_idx).or_default().insert(part_idx);
                remaining -= 1;
            }
        }
    }
    let mut evicted = 0;
    for (item_idx, item) in items.iter_mut().enumerate() {
        let kept_here = keep_parts.get(&item_idx).cloned().unwrap_or_default();
        match item {
            ConversationItem::User(user) => {
                let has_description = user_item_has_image_description(&user.content);
                let mut next = Vec::with_capacity(user.content.len());
                for (part_idx, part) in user.content.drain(..).enumerate() {
                    match part {
                        ContentPart::Image { .. } if !kept_here.contains(&part_idx) => {
                            evicted += 1;
                            if !has_description {
                                next.push(ContentPart::Text {
                                    text: std::sync::Arc::<str>::from(IMAGE_COMPACT_PLACEHOLDER),
                                });
                            }
                        }
                        other => next.push(other),
                    }
                }
                user.content = next;
            }
            ConversationItem::ToolResult(result) => {
                let before = result.images.len();
                let mut idx = 0;
                result.images.retain(|part| {
                    let keep =
                        !matches!(part, ContentPart::Image { .. }) || kept_here.contains(&idx);
                    idx += 1;
                    keep
                });
                let dropped = before - result.images.len();
                if dropped > 0 {
                    evicted += dropped;
                    if !result.content.contains(TOOL_IMAGE_COMPACT_NOTE) {
                        result.content =
                            format!("{}\n\n{TOOL_IMAGE_COMPACT_NOTE}", result.content).into();
                    }
                }
            }
            _ => {}
        }
    }
    evicted
}

/// True when any text part of `parts` already carries an `<image_description>` envelope.
fn user_item_has_image_description(parts: &[ContentPart]) -> bool {
    parts.iter().any(|part| match part {
        ContentPart::Text { text } => text.contains("<image_description>"),
        ContentPart::Image { .. } => false,
    })
}

#[cfg(test)]
mod cap_tests {
    use super::*;
    use supercharge_sampling_types::conversation::UserItem;

    fn img(url: &str) -> ContentPart {
        ContentPart::Image { url: url.into() }
    }

    fn text(s: &str) -> ContentPart {
        ContentPart::Text { text: s.into() }
    }

    fn user(parts: Vec<ContentPart>) -> ConversationItem {
        ConversationItem::User(UserItem {
            content: parts,
            ..Default::default()
        })
    }

    fn count(items: &[ConversationItem]) -> usize {
        inline_image_count(items)
    }

    #[test]
    fn under_cap_is_untouched() {
        let mut items = vec![user(vec![
            text("q"),
            img("data:image/png;base64,A"),
            img("data:image/png;base64,B"),
        ])];
        let evicted = cap_inline_images(&mut items, 5);
        assert_eq!(evicted, 0);
        assert_eq!(count(&items), 2);
    }

    #[test]
    fn over_cap_keeps_newest_and_drops_oldest() {
        let mut items = vec![
            user(vec![img("data:image/png;base64,OLD1"), img("data:image/png;base64,OLD2")]),
            ConversationItem::assistant("ok"),
            user(vec![img("data:image/png;base64,NEW1")]),
        ];
        assert_eq!(count(&items), 3);
        let evicted = cap_inline_images(&mut items, 1);
        assert_eq!(evicted, 2);
        assert_eq!(count(&items), 1, "only the newest survives");
        let ConversationItem::User(last) = items.last().unwrap() else {
            panic!("expected user item")
        };
        assert!(last.content.iter().any(|p| matches!(p, ContentPart::Image { url } if url.contains("NEW1"))));
    }

    #[test]
    fn tool_result_images_count_toward_the_cap() {
        let mut items = vec![
            ConversationItem::tool_result_with_images(
                "c1",
                "read old.png",
                vec![img("data:image/png;base64,T1")],
            ),
            ConversationItem::assistant("ok"),
            ConversationItem::tool_result_with_images(
                "c2",
                "read new.png",
                vec![img("data:image/png;base64,T2")],
            ),
        ];
        let evicted = cap_inline_images(&mut items, 1);
        assert_eq!(evicted, 1);
        assert_eq!(count(&items), 1);
        let ConversationItem::ToolResult(first) = &items[0] else {
            panic!("expected tool result")
        };
        assert!(first.images.is_empty(), "oldest tool image dropped");
        assert!(first.content.contains(TOOL_IMAGE_COMPACT_NOTE));
    }

    #[test]
    fn dropping_tool_image_appends_note_once() {
        let mut items = vec![ConversationItem::tool_result_with_images(
            "c1",
            "read a.png",
            vec![img("data:image/png;base64,T1"), img("data:image/png;base64,T2")],
        )];
        assert_eq!(cap_inline_images(&mut items, 1), 1);
        let ConversationItem::ToolResult(t) = &items[0] else {
            panic!("expected tool result")
        };
        assert_eq!(t.images.len(), 1);
        assert_eq!(
            t.content.matches(TOOL_IMAGE_COMPACT_NOTE).count(),
            1,
            "one note per result, not per dropped image"
        );
    }

    #[test]
    fn user_image_drop_keeps_description_envelope() {
        let mut items = vec![user(vec![
            text("<image_description>\nan old shot\n</image_description>"),
            img("data:image/png;base64,OLD"),
            img("data:image/png;base64,NEW"),
        ])];
        assert_eq!(cap_inline_images(&mut items, 1), 1);
        let ConversationItem::User(u) = &items[0] else {
            panic!("expected user item")
        };
        // The envelope stays; no placeholder is added on top of a real description.
        assert!(u.content.iter().any(|p| matches!(
            p, ContentPart::Text { text } if text.contains("an old shot")
        )));
        assert!(!u.content.iter().any(|p| matches!(
            p, ContentPart::Text { text } if text.contains(IMAGE_COMPACT_PLACEHOLDER)
        )));
    }

    #[test]
    fn plan_overflow_lists_every_image_past_the_cap_oldest_first() {
        // Same order a tool loop accumulates: user shot, then two reads, then a new shot.
        // Cap 2 must name both older images and leave the newest two out of the plan.
        let items = vec![
            user(vec![img("data:image/png;base64,U1")]),
            ConversationItem::tool_result_with_images(
                "c1",
                "read a.png",
                vec![img("data:image/png;base64,T1")],
            ),
            ConversationItem::tool_result_with_images(
                "c2",
                "read b.png",
                vec![img("data:image/png;base64,T2")],
            ),
            user(vec![img("data:image/png;base64,U2")]),
        ];
        let plan = plan_inline_overflow(&items, 2);
        assert_eq!(plan.len(), 2, "every image past the cap, not a per-step slice");
        assert_eq!(plan[0].url, "data:image/png;base64,U1");
        assert!(!plan[0].tool_result);
        assert_eq!(plan[1].url, "data:image/png;base64,T1");
        assert!(plan[1].tool_result);
        assert!(plan.iter().all(|row| row.url != "data:image/png;base64,T2"));
        assert!(plan.iter().all(|row| row.url != "data:image/png;base64,U2"));
        assert!(plan_inline_overflow(&items, 4).is_empty());
        assert_eq!(plan_inline_overflow(&items, 0).len(), 4);
    }

    #[test]
    fn zero_cap_strips_everything() {
        let mut items = vec![
            user(vec![img("data:image/png;base64,A")]),
            ConversationItem::tool_result_with_images(
                "c1",
                "read",
                vec![img("data:image/png;base64,B")],
            ),
        ];
        assert_eq!(cap_inline_images(&mut items, 0), 2);
        assert_eq!(count(&items), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use supercharge_sampling_types::ToolCall;

    fn image(url: impl Into<String>) -> ContentPart {
        ContentPart::Image {
            url: url.into().into(),
        }
    }

    fn data_image(byte: char, bytes: usize) -> ContentPart {
        let prefix = "data:image/png;base64,";
        image(format!(
            "{prefix}{}",
            byte.to_string().repeat(bytes - prefix.len())
        ))
    }

    fn mixed_history() -> Vec<ConversationItem> {
        vec![
            ConversationItem::user_with_parts(vec![
                ContentPart::Text {
                    text: "old user".into(),
                },
                data_image('U', 500),
            ]),
            ConversationItem::assistant_tool_calls(vec![ToolCall {
                id: "call-1".into(),
                name: "read_file".into(),
                arguments: r#"{"target_file":"image.png"}"#.into(),
            }]),
            ConversationItem::tool_result_with_images(
                "call-1",
                "tool text",
                vec![
                    ContentPart::Text {
                        text: "metadata".into(),
                    },
                    data_image('A', 500),
                    data_image('B', 500),
                    data_image('C', 500),
                ],
            ),
            ConversationItem::user_with_parts(vec![data_image('N', 500)]),
            ConversationItem::assistant_tool_calls(vec![ToolCall {
                id: "call-2".into(),
                name: "read_file".into(),
                arguments: r#"{"target_file":"new.png"}"#.into(),
            }]),
            ConversationItem::tool_result_with_images(
                "call-2",
                "new tool text",
                vec![data_image('Z', 500)],
            ),
        ]
    }

    fn expected_after_three_evictions() -> Vec<ConversationItem> {
        let mut expected = mixed_history();
        let Some(ConversationItem::User(user)) = expected.get_mut(0) else {
            panic!("expected user item: {expected:?}");
        };
        let Some(slot) = user.content.get_mut(1) else {
            panic!("expected image part: {:?}", user.content);
        };
        *slot = ContentPart::Text {
            text: IMAGE_COMPACT_PLACEHOLDER.into(),
        };
        let Some(ConversationItem::ToolResult(tool_result)) = expected.get_mut(2) else {
            panic!("expected tool result: {expected:?}");
        };
        tool_result.images.remove(1);
        tool_result.images.remove(1);
        tool_result.content = format!("tool text\n\n{TOOL_IMAGE_COMPACT_NOTE}").into();
        expected
    }

    #[test]
    fn mixed_escaped_urls_measure_exactly() {
        let history = vec![
            ConversationItem::user_with_parts(vec![image("https://example.com/a\"b\\c\n")]),
            ConversationItem::tool_result_with_images(
                "call-1",
                "tool",
                vec![
                    image("https://example.com/d\"e\\f\t"),
                    image("data:image/\"png\\escaped;base64,AAAA"),
                ],
            ),
        ];
        assert_eq!(
            conversation_body_bytes(&history),
            serde_json::to_vec(&history).unwrap().len()
        );
    }

    #[test]
    fn below_trigger_preserves_complete_history() {
        let history = mixed_history();
        let expected = serde_json::to_value(&history).unwrap();
        let budgeted = apply_image_budget(history, None);
        assert_eq!(
            budgeted.outcome,
            ImageBudgetOutcome {
                body_bytes: budgeted.outcome.body_bytes,
                body_bytes_after: budgeted.outcome.body_bytes,
                inline_images: 6,
                needs_image_compaction: false,
                evicted: 0,
            }
        );
        assert_eq!(serde_json::to_value(budgeted.items).unwrap(), expected);
        assert_eq!(IMAGE_COMPACT_TRIGGER_BYTES, 47 * 1024 * 1024);
        assert_eq!(IMAGE_COMPACT_RECLAIM_TARGET_BYTES, 25 * 1024 * 1024);
    }

    #[test]
    fn partial_tool_result_eviction_is_exact_and_ordered() {
        let expected = expected_after_three_evictions();
        let target = conversation_body_bytes(&expected);
        let budgeted = apply_image_budget_with_limits(mixed_history(), 1, target);
        assert_eq!(
            serde_json::to_value(&budgeted.items).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        assert_eq!(
            budgeted.outcome,
            ImageBudgetOutcome {
                body_bytes: conversation_body_bytes(&mixed_history()),
                body_bytes_after: target,
                inline_images: 6,
                needs_image_compaction: true,
                evicted: 3,
            }
        );
        assert_eq!(
            budgeted.outcome.body_bytes_after,
            serde_json::to_vec(&budgeted.items).unwrap().len()
        );
        let Some(ConversationItem::ToolResult(tool_result)) = budgeted.items.get(2) else {
            panic!("expected tool result: {:?}", budgeted.items);
        };
        assert_eq!(tool_result.tool_call_id, "call-1");
        assert_eq!(
            tool_result.content.as_ref(),
            format!("tool text\n\n{TOOL_IMAGE_COMPACT_NOTE}")
        );
        assert_eq!(
            tool_result.content.matches(TOOL_IMAGE_COMPACT_NOTE).count(),
            1
        );
        assert!(
            matches!(tool_result.images.as_slice(), [ContentPart::Text { text }, ContentPart::Image { url }] if text.as_ref() == "metadata" && url.contains('C'))
        );
        assert!(
            matches!(budgeted.items.get(3), Some(ConversationItem::User(user)) if matches!(user.content.first(), Some(ContentPart::Image { url }) if url.contains('N')))
        );
        assert!(
            matches!(budgeted.items.get(5), Some(ConversationItem::ToolResult(result)) if matches!(result.images.first(), Some(ContentPart::Image { url }) if url.contains('Z')))
        );
    }

    #[test]
    fn final_tool_image_removal_reports_exact_omitted_field_size() {
        let history = vec![ConversationItem::tool_result_with_images(
            "call-1",
            "tool",
            vec![data_image('A', 500)],
        )];
        let expected = vec![ConversationItem::tool_result(
            "call-1",
            format!("tool\n\n{TOOL_IMAGE_COMPACT_NOTE}"),
        )];
        let target = conversation_body_bytes(&expected);
        let budgeted = apply_image_budget_with_limits(history, 1, target);
        assert_eq!(
            serde_json::to_value(&budgeted.items).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
        assert_eq!(budgeted.outcome.evicted, 1);
        assert_eq!(budgeted.outcome.body_bytes_after, target);
        assert_eq!(target, serde_json::to_vec(&budgeted.items).unwrap().len());
    }

    #[test]
    fn production_threshold_reclaims_a_batch_to_low_water_mark() {
        let image_bytes = 2 * 1024 * 1024;
        let image_count = IMAGE_COMPACT_TRIGGER_BYTES / image_bytes + 2;
        let history = (0..image_count)
            .map(|index| {
                ConversationItem::user_with_parts(vec![data_image(
                    char::from(b'A' + (index % 26) as u8),
                    image_bytes,
                )])
            })
            .collect();
        let budgeted = apply_image_budget(history, None);

        assert!(budgeted.outcome.body_bytes >= IMAGE_COMPACT_TRIGGER_BYTES);
        assert!(budgeted.outcome.body_bytes_after <= IMAGE_COMPACT_RECLAIM_TARGET_BYTES);
        assert!(budgeted.outcome.evicted > image_count / 4);
        assert!(matches!(
            budgeted.items.last(),
            Some(ConversationItem::User(user))
                if matches!(user.content.first(), Some(ContentPart::Image { .. }))
        ));
        assert_eq!(
            budgeted.outcome.body_bytes_after,
            serde_json::to_vec(&budgeted.items).unwrap().len()
        );
    }

    #[test]
    fn trigger_and_reclaim_boundaries_are_inclusive() {
        let history = vec![ConversationItem::user_with_parts(vec![data_image(
            'A', 500,
        )])];
        let bytes = conversation_body_bytes(&history);

        let at_trigger = apply_image_budget_with_limits(history.clone(), bytes, bytes);
        assert!(at_trigger.outcome.needs_image_compaction);
        assert_eq!(at_trigger.outcome.evicted, 0);
        assert_eq!(
            serde_json::to_value(at_trigger.items).unwrap(),
            serde_json::to_value(&history).unwrap()
        );

        let below_trigger = apply_image_budget_with_limits(history.clone(), bytes + 1, 0);
        assert!(!below_trigger.outcome.needs_image_compaction);
        assert_eq!(below_trigger.outcome.evicted, 0);
        assert_eq!(
            serde_json::to_value(below_trigger.items).unwrap(),
            serde_json::to_value(history).unwrap()
        );
    }
}
