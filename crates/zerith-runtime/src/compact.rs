//! The model's view of the conversation, and how it shrinks.
//!
//! `messages` stays the replay source. A compaction never deletes rows: it
//! appends one user row whose `raw` says `{"summary": {start_id, end_id,
//! supersedes}}`, and replay then hides the rows in `start_id..=end_id` and
//! shows the summary in their place.
//!
//! Shrinking goes in phases, cheapest first:
//! 0. cheap passes (in memory only): identical tool results keep only the
//!    newest copy, and big old results outside the protected tail become
//!    one line ([`History::cheap_passes`]);
//! 1. prune: old tool results lose their body (in memory only, repeatable);
//! 2. summarize: the oldest span becomes one summary row (one model call);
//! 3. drop: if the summary failed or was not enough, the oldest turns go
//!    (in memory only). A compaction failure never fails the turn.

use std::collections::{HashMap, HashSet};

use serde_json::json;
use zerith_providers::ToolCall;
use zerith_providers::{Cancel, ChatMessage, ChatRequest, Client, ProviderError, Role as PRole};
use zerith_sessions::{Message, Role, Store};

use crate::events::TurnLog;
use crate::{Result, RunError};

/// Replaces a tool result dropped to fit the context window.
pub const DROPPED: &str = "[output removed to fit the context]";
/// Replaces an older copy of a tool result repeated later (same tool, same
/// arguments, same output).
pub const DUPLICATE: &str = "[same output repeated further on]";
/// Stands in for a result that was never recorded (crash or cancel mid-step):
/// the API rejects a tool call without an answer.
pub(crate) const INTERRUPTED: &str = "[no result: the turn was interrupted]";
/// The person's own words survive a summary verbatim, up to this many
/// characters in all, newest first (Codex keeps ~20k tokens of them;
/// Hermes always keeps one): a paraphrase can lose a constraint.
const USER_QUOTES_CHARS: usize = 6_000;
/// First line of a summary message, so the model knows what it is reading.
pub const SUMMARY_HEADER: &str = "[summary of the earlier conversation, written automatically]";

/// The fixed instruction of the summary call. Model-facing, so English; the
/// summary keeps the conversation's own language for quotes and names.
/// Sections after opencode's and Hermes Agent's compaction templates (MIT),
/// plus the change state an ISP operator cannot afford to lose.
pub const SUMMARY_PROMPT: &str = "You summarize the start of a conversation between a person and a \
technical agent so the agent can carry on without rereading it. When the text begins with a previous \
summary, update that summary with what came after it instead of rewriting it from scratch. Use these \
sections, in this order, and leave a section out only when it would be empty:\n\
## Goal\nWhat the person asked for, in their terms.\n\
## Constraints\nRules and preferences the person stated (approval before production changes, \
maintenance windows, what not to touch).\n\
## Done\nWhat was completed and verified, with results.\n\
## Device and change state\nFor each device or repository touched: what changed and whether it is \
saved, committed, pushed, or still pending (unsaved running-config, an open `commit confirmed`, \
a scheduled rollback, an uncommitted edit). Pending items first.\n\
## Exact references\nIPs, CIDRs, ASNs, VLANs, VRFs, interface names, hostnames, file paths, code \
symbols, commands and error messages, copied literally.\n\
## Blocked\nWhat failed or waits on the person, and why.\n\
## Next move\nThe single next step the agent was about to take.\n\
Write in the language the person writes in, section titles included (in a Portuguese conversation, \
`## Objetivo`, `## Feito`, `## Próximo passo`...): an English summary turned the agent's next \
replies to English. Never invent anything that is not in the text. At most 700 words.";

/// How many rows `compact_now` reads.
const COMPACT_WINDOW: usize = 500;
/// Context window assumed when neither the provider nor the account says.
// ponytail: one number for every model (Claude 200k, Gemini 1M, GPT 400k);
// a per-model table belongs in the provider catalogue if early summaries hurt.
pub const DEFAULT_CONTEXT: usize = 128_000;
/// History share of the window that triggers a summary before the turn.
pub const AUTO_COMPACT_PCT: usize = 75;
/// Characters of the span sent to the summarizer, at most.
const TRANSCRIPT_CHARS: usize = 60_000;
/// Tokens at the end of the history whose tool results the cheap passes never
/// demote (opencode `PRUNE_PROTECT`).
pub const PROTECT_TOKENS: usize = 40_000;
/// The newest tool results that [`History::prune_tools`] leaves whole, on
/// top of the unread ones: what the model is working from right now.
const PRUNE_KEEP_RESULTS: usize = 6;
/// A tool result shorter than this is not worth deduplicating: the marker
/// would save next to nothing (Hermes `_PRUNE_MIN_CHARS`).
const DEDUPE_MIN_CHARS: usize = 200;
/// An old tool result longer than this becomes one line.
const DEMOTE_MIN_CHARS: usize = 2_000;
/// A `read_file` result with fewer numbered lines than this is not worth
/// replacing with a pointer to earlier reads.
const DEDUPE_READ_MIN_LINES: usize = 10;

/// Writes the summary of a span. A trait so tests (and hosts that prefer a
/// cheaper model) can replace the model call.
pub trait Summarizer {
    fn summarize(&self, transcript: &str, cancel: &Cancel) -> std::result::Result<String, String>;
}

/// The default: the turn's own client and model, one blocking request.
pub struct ClientSummarizer<'a> {
    pub client: &'a Client,
    pub model: &'a str,
}

impl Summarizer for ClientSummarizer<'_> {
    fn summarize(&self, transcript: &str, cancel: &Cancel) -> std::result::Result<String, String> {
        summarize_once(self.client, self.model, transcript, cancel).map_err(|e| e.to_string())
    }
}

/// One summary from one account. Low effort first: a summary needs no deep
/// reasoning, and a thinking model at its default spent the cap before
/// writing a word. A model that still answers empty (it reasoned to the cap,
/// or ignores the hint: 7 of 33 summaries in one session) gets one more try
/// with room and no effort hint.
fn summarize_once(
    client: &Client,
    model: &str,
    transcript: &str,
    cancel: &Cancel,
) -> std::result::Result<String, ProviderError> {
    let req = |effort: bool, max: u32| {
        let r = ChatRequest::new(
            model,
            vec![
                ChatMessage::system(SUMMARY_PROMPT),
                ChatMessage::synthetic_user(transcript),
            ],
        );
        let r = if effort { r.reasoning_effort("low") } else { r };
        r.max_tokens(max)
    };
    let first = client.complete(&req(true, 4000), cancel)?;
    if !first.text.trim().is_empty() || cancel.is_cancelled() {
        return Ok(first.text);
    }
    client.complete(&req(false, 8000), cancel).map(|c| c.text)
}

/// One message of the model's view, with the rows it stands for.
#[derive(Debug, Clone)]
pub struct Item {
    pub msg: ChatMessage,
    /// First and last `messages.id` this item stands for; 0 for an item with
    /// no row (a synthetic "interrupted" result).
    pub lo: i64,
    pub hi: i64,
    /// Set when this item is a summary: the id of its row.
    pub summary_row: Option<i64>,
}

impl Item {
    pub fn plain(msg: ChatMessage) -> Self {
        Self {
            msg,
            lo: 0,
            hi: 0,
            summary_row: None,
        }
    }

    fn row(msg: ChatMessage, id: i64) -> Self {
        Self {
            msg,
            lo: id,
            hi: id,
            summary_row: None,
        }
    }
}

/// Tokens a provider bills for one attached image, about (Claude ~1.6k for a
/// screenshot); the `![..](path)` text itself is a few chars.
#[cfg(test)]
use zerith_providers::IMAGE_TOKENS;

/// A message the person wrote. Not a synthetic note, and not the screenshot a
/// tool attached: that one goes as a real user message so the provider loads
/// the image, but it is the agent's own step. Counted as the person's, the
/// last screenshot of a long turn became "the latest prompt", and the drop
/// phase threw away the 161 steps before it with no summary (one long chat: the
/// VM's key and user, found at 01:06, were gone at 01:18).
pub(crate) fn is_person(m: &ChatMessage) -> bool {
    m.role == PRole::User && !m.synthetic && !m.content.starts_with(zerith_tools::IMAGE_MARKER)
}

/// One message's estimate. The formula lives in `zerith_providers`, so a
/// provider without usage numbers (Muse) reports the same estimate.
fn cost(m: &ChatMessage) -> usize {
    zerith_providers::estimate_message_tokens(m)
}

/// A rough 4 chars per token, plus a little per message for the framing.
pub fn estimate_tokens(msgs: &[ChatMessage]) -> usize {
    zerith_providers::estimate_tokens(msgs)
}

/// What the next request will carry: the system prompt, then `items`.
#[derive(Debug, Clone)]
pub struct History {
    pub system: Vec<ChatMessage>,
    pub items: Vec<Item>,
}

impl History {
    pub fn new(system: Vec<ChatMessage>, items: Vec<Item>) -> Self {
        Self { system, items }
    }

    pub fn chat(&self) -> Vec<ChatMessage> {
        self.system
            .iter()
            .cloned()
            .chain(self.items.iter().map(|i| i.msg.clone()))
            .collect()
    }

    pub fn tokens(&self) -> usize {
        self.system.iter().map(cost).sum::<usize>()
            + self.items.iter().map(|i| cost(&i.msg)).sum::<usize>()
    }

    /// Adds a message that was just stored as row `id`.
    pub fn push(&mut self, msg: ChatMessage, id: i64) {
        self.items.push(Item::row(msg, id));
    }

    /// The call each tool result answers, as `(tool, arguments)`, by index.
    /// `pair` puts every result right after its assistant message, so the
    /// lookup only searches the latest assistant's calls (call ids may repeat
    /// across a resumed session).
    fn call_of(&self) -> Vec<Option<(&str, &str)>> {
        let mut calls: &[ToolCall] = &[];
        self.items
            .iter()
            .map(|it| match it.msg.role {
                PRole::Assistant => {
                    calls = &it.msg.tool_calls;
                    None
                }
                PRole::Tool => {
                    let id = it.msg.tool_call_id.as_deref()?;
                    calls
                        .iter()
                        .find(|c| c.id == id)
                        .map(|c| (c.name.as_str(), c.arguments.as_str()))
                }
                _ => None,
            })
            .collect()
    }

    /// Phase 0, before any summary: deduplicate, then demote big old tool
    /// results outside the newest [`PROTECT_TOKENS`] (at most half of
    /// `budget`, so a small window still has something to demote). Only tool
    /// result bodies change: user and assistant messages and the call/result
    /// pairing stay as they are. Returns `(deduplicated, demoted)`.
    /// Concept after Hermes `agent/context_compressor.py` (dedupe and demote
    /// passes before the summary, MIT) and opencode v1
    /// `session/compaction.ts` prune (protects the last 40k tokens, MIT).
    // ponytail: no opencode-style "only if it frees 20k" floor; these passes
    // run only past the threshold, where any saving helps.
    pub fn cheap_passes(&mut self, budget: usize) -> (usize, usize) {
        let deduped = self.dedupe_tools() + self.dedupe_reads();
        let demoted = self.demote_old_tools(PROTECT_TOKENS.min(budget / 2));
        (deduped, demoted)
    }

    /// An older `read_file` result whose numbered lines are all byte-identical
    /// to lines read later in this turn (often the same file with a shifted
    /// `offset`/`limit`) becomes one pointer; the newest copy stays whole.
    /// The identical-args case is [`Self::dedupe_tools`]'s; this one catches
    /// the overlapping re-reads after the context is pruned.
    pub fn dedupe_reads(&mut self) -> usize {
        let calls: Vec<Option<(String, String)>> = self
            .call_of()
            .into_iter()
            .map(|c| c.map(|(n, a)| (n.to_string(), a.to_string())))
            .collect();
        let mut known: HashMap<String, HashMap<usize, String>> = HashMap::new();
        let mut replaced = 0;
        for i in (0..self.items.len()).rev() {
            if self.items[i].msg.role != PRole::Tool {
                continue;
            }
            let Some((name, args)) = &calls[i] else {
                continue;
            };
            if name != "read_file" {
                continue;
            }
            let Some(path) = serde_json::from_str::<serde_json::Value>(args)
                .ok()
                .and_then(|v| v["path"].as_str().map(str::to_string))
            else {
                continue;
            };
            let lines = numbered_lines(&self.items[i].msg.content);
            if lines.len() < DEDUPE_READ_MIN_LINES {
                continue;
            }
            let seen = known.entry(path.clone()).or_default();
            let all_known = lines
                .iter()
                .all(|(n, text)| seen.get(n).map(String::as_str) == Some(text.as_str()));
            if all_known {
                let shown: String = path
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&path)
                    .chars()
                    .take(80)
                    .collect();
                self.items[i].msg.content = format!(
                    "[the same {} lines of {shown} are read again later in this turn; identical content not repeated here]",
                    lines.len()
                );
                replaced += 1;
            } else {
                for (n, text) in lines {
                    seen.entry(n).or_insert(text);
                }
            }
        }
        replaced
    }

    /// Identical tool results (same tool, arguments and output: a repeated
    /// `show running-config`, the same `read_file`) keep only the newest copy.
    pub fn dedupe_tools(&mut self) -> usize {
        let dups: Vec<usize> = {
            let calls = self.call_of();
            let mut seen = HashSet::new();
            (0..self.items.len())
                .rev()
                .filter(|&i| {
                    let m = &self.items[i].msg;
                    m.role == PRole::Tool
                        && m.content.len() >= DEDUPE_MIN_CHARS
                        && calls[i].is_some_and(|(n, a)| !seen.insert((n, a, m.content.as_str())))
                })
                .collect()
        };
        for &i in &dups {
            self.items[i].msg.content = DUPLICATE.into();
        }
        dups.len()
    }

    /// Tool results before the protected tail (the newest `protect` tokens
    /// and everything from the latest real user message on) longer than
    /// [`DEMOTE_MIN_CHARS`] become one line naming the call, its first line,
    /// and the spill file when there is one.
    pub fn demote_old_tools(&mut self, protect: usize) -> usize {
        let last_user = self
            .items
            .iter()
            .rposition(|i| is_person(&i.msg))
            .unwrap_or(self.items.len());
        let mut tail = 0;
        let mut start = self.items.len();
        for (i, it) in self.items.iter().enumerate().rev() {
            tail += cost(&it.msg);
            if tail > protect {
                break;
            }
            start = i;
        }
        let edits: Vec<(usize, String)> = {
            let calls = self.call_of();
            (0..start.min(last_user))
                .filter_map(|i| {
                    let m = &self.items[i].msg;
                    if m.role != PRole::Tool || m.content.len() <= DEMOTE_MIN_CHARS {
                        return None;
                    }
                    let (name, args) = calls[i].unwrap_or(("ferramenta", ""));
                    Some((i, demoted_line(name, args, &m.content)))
                })
                .collect()
        };
        let n = edits.len();
        for (i, line) in edits {
            self.items[i].msg.content = line;
        }
        n
    }

    /// Phase 1: old tool results, oldest first, until `budget` fits. A long
    /// one keeps a line naming its call and spill file (as phase 0 does), so
    /// the model can read it again; a short one or a second pass empties it.
    /// Results the model has not read yet and the newest few are never
    /// touched ([`Self::prune_floor`]); what they keep over `budget` is left
    /// for the summary. Returns how many results changed: each one rewrites
    /// the prefix the provider had cached, so the caller logs it.
    pub fn prune_tools(&mut self, budget: usize) -> usize {
        let mut total = self.tokens();
        let mut changed = 0;
        let floor = self.prune_floor();
        let calls: Vec<Option<(String, String)>> = self
            .call_of()
            .into_iter()
            .map(|c| c.map(|(n, a)| (n.to_string(), a.to_string())))
            .collect();
        for (i, it) in self.items.iter_mut().enumerate().take(floor) {
            if total <= budget {
                break;
            }
            if it.msg.role != PRole::Tool || it.msg.content == DROPPED {
                continue;
            }
            let before = cost(&it.msg);
            let demoted = it.msg.content.starts_with("[old output of ");
            it.msg.content = match &calls[i] {
                Some((name, args)) if !demoted && it.msg.content.len() > 200 => {
                    demoted_line(name, args, &it.msg.content)
                }
                _ => DROPPED.into(),
            };
            changed += 1;
            total -= before.saturating_sub(cost(&it.msg));
        }
        changed
    }

    /// Where the tail [`Self::prune_tools`] never touches begins: the latest
    /// assistant message (the results after it go to the model in the next
    /// request, unread) or the newest [`PRUNE_KEEP_RESULTS`] results, whichever
    /// reaches further back. Without it a long single-turn run, with every
    /// older result already cut, cut the result of the step that had just
    /// run: a subagent saw 25 steps of "[output removed…]", even for `echo`,
    /// until its deadline, and the summary never ran because the cut made
    /// the history "fit".
    fn prune_floor(&self) -> usize {
        let last_assistant = self
            .items
            .iter()
            .rposition(|i| i.msg.role == PRole::Assistant)
            .unwrap_or(self.items.len());
        let newest_results = self
            .items
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, i)| i.msg.role == PRole::Tool)
            .take(PRUNE_KEEP_RESULTS)
            .last()
            .map_or(self.items.len(), |(i, _)| i);
        last_assistant.min(newest_results)
    }

    /// Skills whose text the model can read right now: a `skill` call whose
    /// result is still whole, and a device skill body a `net_connect`
    /// attached. Not a skill loaded turns ago whose text a summary, a prune
    /// or a demotion took out: counted from every stored row, the Proxmox
    /// skill read on day 7 was "already loaded" on day 9, so the deploy on a
    /// production hypervisor ran with no skill in context.
    pub fn skills_in_context(&self) -> HashSet<String> {
        let removed = |c: &str| {
            c == DROPPED
                || c == DUPLICATE
                || c == INTERRUPTED
                || c.starts_with("[old output of ")
                || c.len() < 300
        };
        let calls = self.call_of();
        let mut out = HashSet::new();
        for (it, call) in self.items.iter().zip(calls) {
            crate::device_skills_seen(&it.msg.content, &mut out);
            if let Some(("skill", args)) = call {
                if !removed(&it.msg.content) {
                    if let Some(name) = serde_json::from_str::<serde_json::Value>(args)
                        .ok()
                        .and_then(|a| a["name"].as_str().map(str::to_string))
                    {
                        out.insert(name);
                    }
                }
            }
        }
        out
    }

    /// Whether the model can still read `text` in this conversation.
    pub(crate) fn shows(&self, text: &str) -> bool {
        self.items.iter().any(|it| it.msg.content.contains(text))
    }

    /// Index of the latest message the person typed (not a synthetic note).
    fn last_real_user(&self) -> Option<usize> {
        self.items.iter().rposition(|i| is_person(&i.msg))
    }

    /// What the person wrote, newest first.
    pub(crate) fn person_texts(&self) -> impl Iterator<Item = &str> {
        self.items
            .iter()
            .rev()
            .filter(|i| is_person(&i.msg))
            .map(|i| i.msg.content.as_str())
    }

    /// Phase 3: whole oldest turns go until `budget` fits. Everything from the
    /// latest user message on is kept.
    /// Returns how many items went.
    pub fn drop_oldest(&mut self, budget: usize) -> usize {
        let start_len = self.items.len();
        // The person's own latest message, not a synthetic note (budget,
        // loop warning, verify nudge) that a long turn adds after it: the
        // task itself must never be dropped.
        // The newest summary sits at index 0 and is the only record of the
        // turns it replaced: dropping it to save a few tokens loses the
        // conversation. With a prompt right after it, the old code drained
        // `..1` and took the summary out.
        let keep_first = usize::from(self.items.first().is_some_and(|i| i.summary_row.is_some()));
        let mut last_user = self.last_real_user().unwrap_or(0);
        while self.tokens() > budget {
            if last_user == 0 {
                break;
            }
            // A turn runs to the next user message, so a tool call never
            // loses its result to the cut. Start past the kept summary, but
            // not at its following turn: that turn is the first to drop.
            let search_from = (keep_first + 1).min(self.items.len());
            let end = self.items[search_from..]
                .iter()
                .position(|i| i.msg.role == PRole::User)
                .map(|p| search_from + p)
                .unwrap_or(self.items.len())
                .min(last_user);
            if end <= keep_first {
                break;
            }
            self.items.drain(keep_first..end);
            last_user -= end - keep_first;
        }
        start_len - self.items.len()
    }

    /// Where phase 2 cuts: `items[..b]` is the span to summarize, the rest is
    /// kept. The kept tail fits `keep` tokens when possible and starts at a
    /// message that is not a tool result (a call never loses its answer).
    /// `None`: nothing worth summarizing.
    ///
    /// The turns before the latest user message go first, and the current
    /// turn is kept whole while that is enough. A long turn is most of the
    /// history, though (a 100-step run after one "continue"): with only a
    /// summary before it, nothing was summarizable, every shrink fell back to
    /// cutting old tool results, which bought little, came back sooner each
    /// time and rewrote the cached prompt on every cut, and the model re-read
    /// the files it had lost. Then the turn's own older steps are summarized
    /// too, up to the kept tail; the person's request goes into the span but
    /// stays verbatim in the summary's quotes ([`user_quotes`]).
    pub fn plan_span(&self, keep: usize) -> Option<usize> {
        let len = self.items.len();
        let mut tail = 0;
        let mut b0 = len;
        for i in (0..len).rev() {
            tail += cost(&self.items[i].msg);
            if tail > keep {
                break;
            }
            b0 = i;
        }
        // A lone summary is already as small as it gets.
        let worth = |b: usize| b > 1 || (b == 1 && self.items[0].summary_row.is_none());
        let last_user = self.last_real_user();
        let before_turn = last_user.map(|lu| {
            (b0.max(1)..=lu)
                .find(|&i| self.items[i].msg.role != PRole::Tool)
                .unwrap_or(lu)
        });
        // Where the current turn starts: the person's message, or, once an
        // earlier mid-turn summary took it in, the newest summary.
        let turn_start =
            last_user.or_else(|| self.items.iter().rposition(|i| i.summary_row.is_some()));
        // Only when the turn alone is over `keep` (the kept tail starts inside it).
        let in_turn = turn_start.filter(|&t| b0 > t).and_then(|t| {
            (b0..len)
                .find(|&i| self.items[i].msg.role == PRole::Assistant)
                .filter(|&b| worth(b) && b > t)
        });
        match (before_turn.filter(|&b| worth(b)), in_turn) {
            // The earlier turns hold enough to matter: the current one stays whole.
            (Some(b), _)
                if self.items[..b].iter().map(|i| cost(&i.msg)).sum::<usize>() >= keep / 2 =>
            {
                Some(b)
            }
            (_, Some(b)) => Some(b),
            (b, None) => b,
        }
    }

    /// `items[..b]` become one summary item.
    fn replace_span(&mut self, b: usize, content: String, lo: i64, hi: i64, row: i64) {
        self.items.splice(
            ..b,
            [Item {
                msg: ChatMessage::synthetic_user(content),
                lo,
                hi,
                summary_row: Some(row),
            }],
        );
    }
}

/// `read_file` result: numbered lines (`<n>\t<text>`), ignoring anything else.
fn numbered_lines(content: &str) -> Vec<(usize, String)> {
    content
        .lines()
        .filter_map(|line| {
            let (n, text) = line.split_once('\t')?;
            let n: usize = n.trim().parse().ok()?;
            Some((n, text.to_string()))
        })
        .collect()
}

/// One line for a demoted tool result: `[old output of <tool> (<args>)
/// removed, N lines: <first line>…]`, plus the spill file when the output
/// names one, so the model knows it can read it again.
/// An external-content result keeps its `[external content from ...]` header
/// as first line, so none of its body leaves the wrapper.
fn demoted_line(name: &str, args: &str, content: &str) -> String {
    let clip = |s: &str, n: usize| -> String {
        let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if flat.chars().count() > n {
            format!("{}…", flat.chars().take(n).collect::<String>())
        } else {
            flat
        }
    };
    let first = content.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    // spill.rs writes `saída completa: <path> (N linhas)`, RTK `...: <path>; use`.
    let spill = content.split_once("saída completa: ").map(|(_, rest)| {
        let end = [rest.find(" ("), rest.find(';'), rest.find('\n')]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(rest.len());
        format!("; full output in {}", &rest[..end])
    });
    format!(
        "[old output of {name} ({}) removed, {} lines: {}…{}]",
        clip(args, 80),
        content.lines().count(),
        clip(first, 120),
        spill.unwrap_or_default()
    )
}

/// Shrinks `msgs` to `budget` tokens without a model call: the cheap passes,
/// then old tool results lose their body, then whole oldest turns go. The
/// leading system prompt and everything from the latest user message on are
/// kept.
pub fn fit_context(msgs: &mut Vec<ChatMessage>, budget: usize) {
    let lead = msgs.iter().take_while(|m| m.role == PRole::System).count();
    let items = msgs.split_off(lead).into_iter().map(Item::plain).collect();
    let mut h = History::new(std::mem::take(msgs), items);
    h.cheap_passes(budget);
    let _ = h.prune_tools(budget);
    let _ = h.drop_oldest(budget);
    *msgs = h.chat();
}

/// What a finished compaction did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactReport {
    /// Messages replaced by the summary.
    pub summarized: usize,
    /// The row range now hidden from replay.
    pub start_id: i64,
    pub end_id: i64,
    /// The row holding the summary.
    pub summary_id: i64,
    pub tokens_before: usize,
    pub tokens_after: usize,
}

fn transcript(items: &[Item]) -> String {
    let per = (TRANSCRIPT_CHARS / items.len().max(1)).clamp(200, 4000);
    let mut out = String::new();
    for it in items {
        let m = &it.msg;
        // A previous summary goes whole, first: the new one updates it.
        if it.summary_row.is_some() {
            out.push_str(&format!("[previous summary]\n{}\n", m.content));
            continue;
        }
        let who = match m.role {
            PRole::System => "system",
            PRole::User if is_person(m) => "person",
            PRole::User => "note",
            PRole::Assistant => "agent",
            PRole::Tool => "tool result",
        };
        let body: String = m.content.chars().take(per).collect();
        out.push_str(&format!("[{who}] {body}\n"));
        for c in &m.tool_calls {
            let args: String = c.arguments.chars().take(300).collect();
            out.push_str(&format!("[called {}] {args}\n", c.name));
        }
    }
    out
}

/// The person's own messages in the span, newest first up to `budget`
/// characters, put back in order: they ride under the summary word for
/// word. Quotes kept by an earlier summary are carried over.
fn user_quotes(items: &[Item], budget: usize) -> String {
    let mut picked: Vec<String> = Vec::new();
    let mut used = 0;
    for it in items.iter().rev() {
        let m = &it.msg;
        let texts: Vec<String> = if it.summary_row.is_some() {
            m.content
                .split_once(QUOTES_HEADER)
                .map(|(_, q)| {
                    q.lines()
                        .filter_map(|l| l.strip_prefix("> "))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        } else if is_person(m) && !m.content.trim().is_empty() {
            vec![m.content.split_whitespace().collect::<Vec<_>>().join(" ")]
        } else {
            continue;
        };
        for t in texts.into_iter().rev() {
            let t: String = t.chars().take(1_500).collect();
            if used + t.len() > budget {
                break;
            }
            used += t.len();
            picked.push(t);
        }
    }
    if picked.is_empty() {
        return String::new();
    }
    picked.reverse();
    let lines: Vec<String> = picked.iter().map(|t| format!("> {t}")).collect();
    format!("\n\n{QUOTES_HEADER}\n{}", lines.join("\n"))
}

/// Heads the verbatim quotes under a summary.
const QUOTES_HEADER: &str = "[the person's own words, verbatim]";

/// Heads the children's reports carried under a summary.
const REPORTS_HEADER: &str = "[subagent reports already delivered, verbatim]";
/// Room for those reports under one summary, and for one of them.
const REPORTS_CHARS: usize = 12_000;
const REPORT_CHARS: usize = 6_000;

/// What the loop hands over when background children finish (one `## id
/// (name)` section each). A summary used to fold these into a line or two
/// while the parent still worked from them: one long chat lost a ten-bug review
/// and ran it again.
fn is_children_report(content: &str) -> bool {
    content.starts_with("[Subagente em segundo plano terminou")
        || content.starts_with("[Os subagentes em segundo plano terminaram")
}

/// The `## sub-N (...)` sections of a report or of an earlier summary's
/// carried block. Split on the id, not on `## `: a report has its own
/// headings.
fn report_sections(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("## sub-") {
        let body = &rest[at..];
        let end = body[3..].find("\n## sub-").map_or(body.len(), |e| e + 3);
        out.push(body[..end].trim_end().to_string());
        rest = &body[end..];
    }
    out
}

/// The newest children's reports handed over in `items` (and those an
/// earlier summary carried), word for word within `budget` characters, in
/// order. Ids that did not fit are named, with how to read them again.
fn child_reports(items: &[Item], budget: usize) -> String {
    let mut picked: Vec<String> = Vec::new();
    let mut left_out: Vec<String> = Vec::new();
    let mut used = 0;
    for it in items.iter().rev() {
        let m = &it.msg;
        let sections = if it.summary_row.is_some() {
            m.content
                .split_once(REPORTS_HEADER)
                .map(|(_, r)| report_sections(r.split(QUOTES_HEADER).next().unwrap_or("")))
                .unwrap_or_default()
        } else if m.role == PRole::User && is_children_report(&m.content) {
            report_sections(&m.content)
        } else {
            continue;
        };
        for sec in sections.into_iter().rev() {
            let sec = if sec.chars().count() > REPORT_CHARS {
                let head: String = sec.chars().take(REPORT_CHARS).collect();
                format!("{head}… [cortado]")
            } else {
                sec
            };
            if used + sec.len() > budget {
                let id = sec
                    .trim_start_matches("## ")
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_string();
                left_out.push(id);
                continue;
            }
            used += sec.len();
            picked.push(sec);
        }
    }
    if picked.is_empty() && left_out.is_empty() {
        return String::new();
    }
    picked.reverse();
    let mut block = format!("\n\n{REPORTS_HEADER}\n{}", picked.join("\n\n"));
    if !left_out.is_empty() {
        left_out.reverse();
        block.push_str(&format!(
            "\n\n[sem espaço aqui: {}; `agent_manage action=result id=<id>` traz o texto de novo enquanto o app não reinicia]",
            left_out.join(", ")
        ));
    }
    block
}

/// Phase 2 on `hist`: summarize the oldest span, store the summary row, swap
/// the span for it. Brackets the work with `compaction/start` ..
/// `compaction/end`; a start without an end is a crash. `Ok(None)`: nothing
/// to summarize. `Err`: the summary failed; `hist` is untouched and the end
/// event says so.
#[allow(clippy::too_many_arguments)]
pub(crate) fn summarize_into(
    store: &Store,
    session_id: &str,
    hist: &mut History,
    keep: usize,
    summarizer: &dyn Summarizer,
    cancel: &Cancel,
    log: &TurnLog<'_>,
    trigger: &str,
) -> std::result::Result<Option<CompactReport>, String> {
    let Some(b) = hist.plan_span(keep) else {
        return Ok(None);
    };
    summarize_span(
        store,
        session_id,
        hist,
        b,
        keep,
        &mut |span| summarizer.summarize(&transcript(span), cancel),
        cancel,
        log,
        trigger,
    )
}

/// [`summarize_into`] with a summary of the span written earlier, on a side
/// thread ([`Prefire`]): `hist.items[..b]` becomes `text` at once, through
/// the same checks and the same stored row as a summary written now.
#[allow(clippy::too_many_arguments)]
pub(crate) fn summarize_prepared(
    store: &Store,
    session_id: &str,
    hist: &mut History,
    ready: Prepared,
    cancel: &Cancel,
    log: &TurnLog<'_>,
    trigger: &str,
) -> std::result::Result<Option<CompactReport>, String> {
    let Prepared { b, keep, text } = ready;
    let mut text = Some(text);
    summarize_span(
        store,
        session_id,
        hist,
        b,
        keep,
        &mut |_| text.take().ok_or_else(|| "resumo já usado".to_string()),
        cancel,
        log,
        trigger,
    )
}

/// Replaces `hist.items[..b]` with the summary `write` returns for it, stored
/// as one summary row. `keep` caps the quotes and reports appended to it.
#[allow(clippy::too_many_arguments)]
fn summarize_span(
    store: &Store,
    session_id: &str,
    hist: &mut History,
    b: usize,
    keep: usize,
    write: &mut dyn FnMut(&[Item]) -> std::result::Result<String, String>,
    cancel: &Cancel,
    log: &TurnLog<'_>,
    trigger: &str,
) -> std::result::Result<Option<CompactReport>, String> {
    let span = &hist.items[..b];
    let ids: Vec<&Item> = span.iter().filter(|i| i.lo > 0).collect();
    let (Some(lo), Some(hi)) = (
        ids.iter().map(|i| i.lo).min(),
        ids.iter().map(|i| i.hi).max(),
    ) else {
        return Ok(None);
    };
    let supersedes: Vec<i64> = span.iter().filter_map(|i| i.summary_row).collect();
    let snapshot_max_id = hist
        .items
        .iter()
        .map(|i| i.hi.max(i.summary_row.unwrap_or(0)))
        .max()
        .unwrap_or(hi);
    let expected_ids: Vec<i64> = ids
        .iter()
        .map(|it| it.summary_row.unwrap_or(it.lo))
        .collect();
    let tokens_before = hist.tokens();
    log.emit(
        "compaction/start",
        json!({"trigger": trigger, "items": b, "start_id": lo, "end_id": hi,
               "tokens_before": tokens_before}),
    );
    let fail = |e: String| {
        log.emit("compaction/end", json!({"ok": false, "error": e}));
        Err(e)
    };
    // Checked before the (paid, slow) summary too: a doomed span must not
    // call the summarizer on every step only to throw the text away.
    match skip_reason(
        store,
        session_id,
        snapshot_max_id,
        &expected_ids,
        &supersedes,
        lo,
        hi,
    ) {
        Ok(Some(reason)) => {
            log.emit(
                "compaction/end",
                json!({"ok": false, "skipped": true, "reason": reason}),
            );
            return Ok(None);
        }
        Ok(None) => {}
        Err(e) => return fail(e),
    }
    let text = match write(span) {
        Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
        Ok(_) => return fail("resumo vazio".into()),
        Err(e) => return fail(e),
    };
    if cancel.is_cancelled() {
        log.emit(
            "compaction/end",
            json!({"ok": false, "skipped": true, "reason": "cancelled"}),
        );
        return Ok(None);
    }
    // The summary's own quote block is dropped: the quotes are rebuilt from
    // the span, so a model that copied or edited them cannot change them.
    let text = text
        .split_once(QUOTES_HEADER)
        .map_or(text.as_str(), |(t, _)| t);
    let text = text
        .split_once(REPORTS_HEADER)
        .map_or(text, |(t, _)| t)
        .trim_end();
    // At most a quarter of the tail kept (~4 chars a token): a small
    // window must not lose the summary to its own quotes.
    let quotes = user_quotes(span, USER_QUOTES_CHARS.min(keep));
    let reports = child_reports(span, REPORTS_CHARS.min(keep));
    let content = format!("{SUMMARY_HEADER}\n{text}{reports}{quotes}");
    let raw_json =
        json!({"summary": {"start_id": lo, "end_id": hi, "supersedes": supersedes}}).to_string();

    struct ImmediateTx<'a>(&'a Store, bool);
    impl<'a> ImmediateTx<'a> {
        fn begin(store: &'a Store) -> std::result::Result<Self, String> {
            store
                .conn()
                .execute_batch("BEGIN IMMEDIATE")
                .map_err(|e| e.to_string())?;
            Ok(Self(store, false))
        }
        fn commit(mut self) -> std::result::Result<(), String> {
            self.0
                .conn()
                .execute_batch("COMMIT")
                .map_err(|e| e.to_string())?;
            self.1 = true;
            Ok(())
        }
    }
    impl Drop for ImmediateTx<'_> {
        fn drop(&mut self) {
            if !self.1 {
                let _ = self.0.conn().execute_batch("ROLLBACK");
            }
        }
    }

    enum TxOutcome {
        Inserted(i64),
        Skipped(&'static str),
    }

    let tx_outcome = {
        let tx = match ImmediateTx::begin(store) {
            Ok(t) => t,
            Err(e) => return fail(e),
        };
        let check = (|| -> std::result::Result<TxOutcome, String> {
            if let Some(reason) = skip_reason(
                store,
                session_id,
                snapshot_max_id,
                &expected_ids,
                &supersedes,
                lo,
                hi,
            )? {
                return Ok(TxOutcome::Skipped(reason));
            }
            let conn = store.conn();
            let ts = zerith_sessions::migrations::now_ms();
            conn.execute(
                "INSERT INTO messages(session_id, role, content, tool_name, tool_calls, reasoning, token_count, created_at, raw)
                 VALUES (?1, ?2, ?3, NULL, NULL, NULL, NULL, ?4, ?5)",
                (session_id, "user", &content, ts, &raw_json),
            )
            .map_err(|e| e.to_string())?;
            let id = conn.last_insert_rowid();
            conn.execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                (ts, session_id),
            )
            .map_err(|e| e.to_string())?;
            Ok(TxOutcome::Inserted(id))
        })();
        match check {
            Ok(TxOutcome::Inserted(id)) => {
                if let Err(e) = tx.commit() {
                    return fail(e);
                }
                TxOutcome::Inserted(id)
            }
            Ok(TxOutcome::Skipped(reason)) => {
                drop(tx);
                TxOutcome::Skipped(reason)
            }
            Err(e) => {
                drop(tx);
                return fail(e);
            }
        }
    };
    let row = match tx_outcome {
        TxOutcome::Inserted(id) => id,
        TxOutcome::Skipped(reason) => {
            log.emit(
                "compaction/end",
                json!({"ok": false, "skipped": true, "reason": reason}),
            );
            return Ok(None);
        }
    };
    log.emit(
        "compaction/summary",
        json!({"summary": text, "start_id": lo, "end_id": hi, "summary_id": row,
               "supersedes": supersedes, "items": b}),
    );
    hist.replace_span(b, content, lo, hi, row);
    let tokens_after = hist.tokens();
    log.emit(
        "compaction/end",
        json!({"ok": true, "tokens_before": tokens_before, "tokens_after": tokens_after}),
    );
    Ok(Some(CompactReport {
        summarized: b,
        start_id: lo,
        end_id: hi,
        summary_id: row,
        tokens_before,
        tokens_after,
    }))
}

/// Why storing a summary of `lo..=hi` would be wrong now, if it would: the
/// session is gone, rows arrived after the snapshot, a row of the span was
/// rewound, or a live summary already covers part of it. A summary named in
/// any live summary's `supersedes` is dead, whatever its flag says (the same
/// rule as [`replay_items`]).
#[allow(clippy::too_many_arguments)]
fn skip_reason(
    store: &Store,
    session_id: &str,
    snapshot_max_id: i64,
    expected_ids: &[i64],
    supersedes: &[i64],
    lo: i64,
    hi: i64,
) -> std::result::Result<Option<&'static str>, String> {
    let conn = store.conn();
    let session_exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sessions WHERE id = ?1",
            (session_id,),
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if session_exists == 0 {
        return Ok(Some("session_deleted"));
    }
    let db_max_id: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(id), 0) FROM messages WHERE session_id = ?1",
            (session_id,),
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if db_max_id > snapshot_max_id {
        return Ok(Some("stale_snapshot"));
    }
    let mut sup_stmt = conn
        .prepare("SELECT superseded FROM messages WHERE id = ?1 AND session_id = ?2")
        .map_err(|e| e.to_string())?;
    for &row_id in expected_ids {
        let sup: std::result::Result<i64, _> =
            sup_stmt.query_row((row_id, session_id), |r| r.get(0));
        if sup.ok() != Some(0) {
            return Ok(Some("superseded_or_missing"));
        }
    }
    let mut sum_stmt = conn
        .prepare(
            "SELECT id, raw FROM messages WHERE session_id = ?1 AND superseded = 0
             AND CASE WHEN raw IS NULL OR NOT json_valid(raw) THEN 0
                 ELSE json_type(raw, '$.summary.start_id') IS NOT NULL END",
        )
        .map_err(|e| e.to_string())?;
    let summaries: Vec<(i64, serde_json::Value)> = sum_stmt
        .query_map((session_id,), |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|(id, raw)| Some((id, serde_json::from_str(&raw).ok()?)))
        .collect();
    let dead: HashSet<i64> = summaries
        .iter()
        .filter_map(|(_, v)| v["summary"]["supersedes"].as_array())
        .flatten()
        .filter_map(|v| v.as_i64())
        .chain(supersedes.iter().copied())
        .collect();
    let covered = summaries.iter().any(|(id, v)| {
        let s = &v["summary"];
        !dead.contains(id)
            && matches!((s["start_id"].as_i64(), s["end_id"].as_i64()),
                        (Some(s_lo), Some(s_hi)) if s_lo <= hi && s_hi >= lo)
    });
    Ok(covered.then_some("already_summarized"))
}

/// Manual compaction (a future `/compact`): everything before the latest user
/// message becomes one summary row. `Ok(None)` when there is nothing to
/// summarize. Unlike the automatic path, a failed summary is an error here:
/// the person asked for it.
pub fn compact_now(
    store: &Store,
    client: &Client,
    session_id: &str,
    model: &str,
    cancel: &Cancel,
    summarizer: Option<&dyn Summarizer>,
) -> Result<Option<CompactReport>> {
    let default = ClientSummarizer { client, model };
    compact_with(
        store,
        session_id,
        summarizer.unwrap_or(&default),
        cancel,
        "manual",
    )
}

fn compact_with(
    store: &Store,
    session_id: &str,
    summarizer: &dyn Summarizer,
    cancel: &Cancel,
    trigger: &str,
) -> Result<Option<CompactReport>> {
    compact_keep(store, session_id, summarizer, cancel, trigger, 0)
}

/// [`compact_with`] keeping the newest `keep` tokens out of the summary.
fn compact_keep(
    store: &Store,
    session_id: &str,
    summarizer: &dyn Summarizer,
    cancel: &Cancel,
    trigger: &str,
    keep: usize,
) -> Result<Option<CompactReport>> {
    store
        .session(session_id)?
        .ok_or_else(|| RunError::NoSession(session_id.to_string()))?;
    let rows = store.recent_messages(session_id, COMPACT_WINDOW)?;
    let mut hist = History::new(Vec::new(), replay_items(&rows));
    let log = TurnLog::outside_turn(store, session_id);
    summarize_into(
        store, session_id, &mut hist, keep, summarizer, cancel, &log, trigger,
    )
    .map_err(|e| RunError::Provider(ProviderError::Transport(e)))
}

/// What one compaction did, for the `PostCompact` hook.
#[derive(Debug, Default)]
pub(crate) struct CompactDone<'a> {
    /// `auto` (pressure inside a turn or before one) or `manual` (`/compact`).
    pub trigger: &'a str,
    pub tokens_before: usize,
    pub tokens_after: usize,
    /// Repeated tool outputs collapsed, old big ones demoted (cheap passes).
    pub deduped: usize,
    pub demoted: usize,
    /// Old turns dropped whole (the last resort).
    pub dropped: usize,
    pub summary: Option<&'a CompactReport>,
}

/// Fires `PostCompact` (informational: its output changes nothing). Called
/// only when something was compacted.
pub(crate) fn post_compact(
    settings: &zerith_core::Settings,
    log: &TurnLog<'_>,
    session_id: &str,
    cwd: &std::path::Path,
    done: &CompactDone<'_>,
) {
    use zerith_core::hooks::{run_hooks, HookEvent, HookPayload};
    if settings.hooks.post_compact.is_empty() {
        return;
    }
    let mut extra = json!({
        "trigger": done.trigger,
        "tokens_before": done.tokens_before,
        "tokens_after": done.tokens_after,
        "deduped": done.deduped,
        "demoted": done.demoted,
        "dropped": done.dropped,
        "summarized": done.summary.is_some(),
    });
    if let Some(r) = done.summary {
        extra["summary"] = json!({"messages": r.summarized, "start_id": r.start_id,
                                  "end_id": r.end_id, "summary_id": r.summary_id});
    }
    let serde_json::Value::Object(extra) = extra else {
        return;
    };
    let out = run_hooks(
        HookEvent::PostCompact,
        &HookPayload {
            session_id: session_id.to_string(),
            cwd: cwd.to_path_buf(),
            subject: Some(done.trigger.to_string()),
            extra,
            ..Default::default()
        },
        settings,
    );
    for err in &out.errors {
        log.emit("hook/error", json!({"event": "PostCompact", "error": err}));
    }
}

/// Whether a history of `tokens` should be summarized before the next turn:
/// past `pct`% of the window (`context_limit`, else [`DEFAULT_CONTEXT`]).
pub fn needs_compaction_at(tokens: usize, context_limit: Option<u32>, pct: usize) -> bool {
    tokens * 100 > window_of(context_limit) * pct
}

fn window_of(context_limit: Option<u32>) -> usize {
    context_limit
        .filter(|&l| l > 0)
        .map_or(DEFAULT_CONTEXT, |l| l as usize)
}

/// Whether a history of `tokens` should be summarized before the next turn:
/// past [`AUTO_COMPACT_PCT`] of the window (`context_limit`, else
/// [`DEFAULT_CONTEXT`]).
pub fn needs_compaction(tokens: usize, context_limit: Option<u32>) -> bool {
    needs_compaction_at(tokens, context_limit, AUTO_COMPACT_PCT)
}

/// Picks the configured summarization model (`compact_model` -> `explore_model`
/// -> active conversation model).
pub(crate) fn compact_model_spec<'a>(
    settings: &'a zerith_core::Settings,
    fallback: &'a str,
) -> &'a str {
    settings
        .routing
        .compact_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            settings
                .routing
                .explore_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        // A summary is a cheap job, and the main account is the one most
        // likely rate-limited mid-session (17 summaries in a row failed on a
        // 429 and the chat grew from 115k to 325k tokens a step). The
        // subagent model is already the "cheaper, elsewhere" choice.
        .or_else(|| {
            settings
                .routing
                .subagent_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback)
}

/// A summarizer that tries account after account: the compact/subagent
/// model's, then the session model's own (the gateway resolves them with
/// their OAuth login), and the turn's bare client only when no account
/// resolved at all. An account in cooldown is skipped and a refused one is
/// put in cooldown, so one 429 does not leave the history to grow. Before,
/// the last resort was the turn's client, which in the desktop app has no
/// login: "no api key configured" ended 5 of 33 summaries.
pub(crate) struct FailoverSummarizer<'a> {
    pub chain: Vec<zerith_providers::RouteCandidate>,
    pub last: Option<(&'a Client, &'a str)>,
    pub store: Option<&'a Store>,
}

impl Summarizer for FailoverSummarizer<'_> {
    fn summarize(&self, transcript: &str, cancel: &Cancel) -> std::result::Result<String, String> {
        let mut errs = Vec::new();
        for c in &self.chain {
            if cancel.is_cancelled() {
                return Err("cancelado".into());
            }
            let free = self.store.is_none_or(|s| {
                s.is_account_available(
                    &c.account_id,
                    c.window_hours,
                    c.quota_tokens,
                    c.quota_requests,
                )
                .unwrap_or(true)
            });
            if !free {
                errs.push(format!("{}: em cooldown", c.account_id));
                continue;
            }
            let mut cfg = c.config.clone();
            cfg.account_id = Some(c.account_id.clone());
            let client = match Client::new(cfg) {
                Ok(cl) => cl,
                Err(e) => {
                    errs.push(format!("{}: {e}", c.account_id));
                    continue;
                }
            };
            match summarize_once(&client, &c.model, transcript, cancel) {
                Ok(t) if !t.trim().is_empty() => return Ok(t),
                Ok(_) => errs.push(format!("{}/{}: resumo vazio", c.account_id, c.model)),
                Err(ProviderError::Cancelled) => return Err("cancelado".into()),
                Err(e) => {
                    let cooldown = zerith_providers::suggested_cooldown_ms(&e);
                    if let (Some(s), true) = (self.store, cooldown > 0) {
                        let until = zerith_sessions::migrations::now_ms()
                            .saturating_add(i64::try_from(cooldown).unwrap_or(i64::MAX));
                        let _ = s.set_account_cooldown(&c.account_id, until, Some(&e.to_string()));
                    }
                    errs.push(format!("{}/{}: {e}", c.account_id, c.model));
                }
            }
        }
        if let Some((client, model)) = self.last {
            match summarize_once(client, model, transcript, cancel) {
                Ok(t) if !t.trim().is_empty() => return Ok(t),
                Ok(_) => errs.push(format!("{model}: resumo vazio")),
                Err(e) => errs.push(format!("{model}: {e}")),
            }
        }
        Err(if errs.is_empty() {
            "nenhuma conta disponível para o resumo".into()
        } else {
            errs.join("; ")
        })
    }
}

impl FailoverSummarizer<'_> {
    /// The same chain with nothing borrowed, for a side thread.
    pub(crate) fn detach(&self) -> DetachedSummarizer {
        DetachedSummarizer {
            chain: self.chain.clone(),
            last: self.last.map(|(c, m)| (c.config().clone(), m.to_string())),
            db: self
                .store
                .and_then(|s| s.conn().path().map(str::to_string))
                .filter(|p| !p.is_empty()),
        }
    }
}

/// A [`FailoverSummarizer`] that owns what it needs: it opens its own store
/// connection and clients on the thread that summarizes.
pub(crate) struct DetachedSummarizer {
    chain: Vec<zerith_providers::RouteCandidate>,
    last: Option<(zerith_providers::ProviderConfig, String)>,
    db: Option<String>,
}

impl DetachedSummarizer {
    pub(crate) fn summarize(
        &self,
        transcript: &str,
        cancel: &Cancel,
    ) -> std::result::Result<String, String> {
        let store = self.db.as_deref().and_then(|p| Store::open(p).ok());
        let last = self
            .last
            .as_ref()
            .and_then(|(cfg, m)| Client::new(cfg.clone()).ok().map(|c| (c, m.as_str())));
        FailoverSummarizer {
            chain: self.chain.clone(),
            last: last.as_ref().map(|(c, m)| (c, *m)),
            store: store.as_ref(),
        }
        .summarize(transcript, cancel)
    }
}

/// A summary of what the next in-turn compaction will take, written on a
/// side thread before the turn needs it. Written at the line, it held the
/// turn up: 34 in-turn summaries in a month of use waited 19 s in the
/// median, 11 minutes in all. Started a little before the line, it is
/// usually ready when the line is crossed, and storing it takes no time.
/// Idea from grok-build's "prefire" compaction (Apache-2.0); the code is
/// Zerith's.
#[derive(Default)]
pub(crate) struct Prefire {
    job: Option<PrefireJob>,
}

struct PrefireJob {
    /// `(lo, hi, summary_row)` of each item of the span: the summary is used
    /// only while that span is still the front of the history.
    ids: Vec<(i64, i64, Option<i64>)>,
    keep: usize,
    rx: std::sync::mpsc::Receiver<std::result::Result<String, String>>,
    stop: Cancel,
}

/// A summary ready to store: `items[..b]` become `text`; `keep` as in
/// [`summarize_into`].
pub(crate) struct Prepared {
    pub b: usize,
    pub keep: usize,
    pub text: String,
}

impl Prefire {
    pub(crate) fn idle(&self) -> bool {
        self.job.is_none()
    }

    /// Starts writing the summary that a compaction keeping the newest `keep`
    /// tokens would store now. `write` gets the span's transcript and a
    /// cancel token this `Prefire` owns, on its own thread. Returns the
    /// span's first and last row, or `None` with nothing to summarize.
    pub(crate) fn start(
        &mut self,
        hist: &History,
        keep: usize,
        write: impl FnOnce(String, Cancel) -> std::result::Result<String, String> + Send + 'static,
    ) -> Option<(i64, i64)> {
        let b = hist.plan_span(keep)?;
        let span = &hist.items[..b];
        let lo = span.iter().filter(|i| i.lo > 0).map(|i| i.lo).min()?;
        let hi = span.iter().map(|i| i.hi).max()?;
        let ids = span.iter().map(|i| (i.lo, i.hi, i.summary_row)).collect();
        let text = transcript(span);
        let (tx, rx) = std::sync::mpsc::channel();
        let stop = Cancel::default();
        let c = stop.clone();
        std::thread::spawn(move || {
            let _ = tx.send(write(text, c));
        });
        self.clear();
        self.job = Some(PrefireJob {
            ids,
            keep,
            rx,
            stop,
        });
        Some((lo, hi))
    }

    /// The summary, when its span is still the front of `hist`; one still
    /// being written is waited for (`cancel` ends the wait). Otherwise it is
    /// dropped and `None` says to summarize now.
    pub(crate) fn take(&mut self, hist: &History, cancel: &Cancel) -> Option<Prepared> {
        use std::sync::mpsc::RecvTimeoutError;
        let job = self.job.take()?;
        let b = job.ids.len();
        let fits = hist.items.len() >= b
            && hist.items[..b]
                .iter()
                .zip(&job.ids)
                .all(|(i, id)| (i.lo, i.hi, i.summary_row) == *id);
        if !fits {
            job.stop.cancel();
            return None;
        }
        loop {
            match job.rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(Ok(text)) if !text.trim().is_empty() => {
                    return Some(Prepared {
                        b,
                        keep: job.keep,
                        text,
                    })
                }
                Ok(_) => return None,
                Err(RecvTimeoutError::Timeout) if !cancel.is_cancelled() => {}
                Err(_) => {
                    job.stop.cancel();
                    return None;
                }
            }
        }
    }

    /// Stops and forgets the summary being written.
    pub(crate) fn clear(&mut self) {
        if let Some(j) = self.job.take() {
            j.stop.cancel();
        }
    }
}

impl Drop for Prefire {
    fn drop(&mut self) {
        self.clear();
    }
}

/// The summarizer for a session on `model`: the compact/subagent model's
/// accounts first, then the session model's accounts, each once; the turn's
/// own client only when neither resolves to an account.
pub(crate) fn summarizer_for<'a>(
    settings: &zerith_core::Settings,
    model: &str,
    turn_client: &'a Client,
    turn_model: &'a str,
    store: Option<&'a Store>,
) -> FailoverSummarizer<'a> {
    let spec = compact_model_spec(settings, model);
    let mut chain: Vec<zerith_providers::RouteCandidate> = Vec::new();
    for s in [spec, model] {
        for c in crate::resolve_gateway(settings, s, turn_client.config())
            .0
            .candidates
        {
            if !chain
                .iter()
                .any(|k| k.account_id == c.account_id && k.model == c.model)
            {
                chain.push(c);
            }
        }
    }
    FailoverSummarizer {
        last: chain.is_empty().then_some((turn_client, turn_model)),
        chain,
        store,
    }
}

/// `auto_compact` for the account `model` is routed to: its window (the
/// account's, else the model table), its client as the summarizer, and no
/// summary at all when billion-context folds that account's history. The
/// one every host calls before a turn.
pub fn auto_compact_routed(
    store: &Store,
    settings: &zerith_core::Settings,
    client: &Client,
    session_id: &str,
    model: &str,
    history: usize,
    cancel: &Cancel,
) -> Result<Option<CompactReport>> {
    auto_compact_routed_at(
        store,
        settings,
        client,
        session_id,
        model,
        history,
        AUTO_COMPACT_PCT,
        cancel,
    )
}

/// Background pre-compaction trigger at 70% of the active model's context window.
pub fn pre_compact_routed(
    store: &Store,
    settings: &zerith_core::Settings,
    client: &Client,
    session_id: &str,
    model: &str,
    history: usize,
    cancel: &Cancel,
) -> Result<Option<CompactReport>> {
    auto_compact_routed_at(
        store, settings, client, session_id, model, history, 70, cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn auto_compact_routed_at(
    store: &Store,
    settings: &zerith_core::Settings,
    client: &Client,
    session_id: &str,
    model: &str,
    history: usize,
    threshold_pct: usize,
    cancel: &Cancel,
) -> Result<Option<CompactReport>> {
    let first = crate::resolve_gateway(settings, model, client.config())
        .0
        .candidates
        .into_iter()
        .next();
    // billion-context folds on the wire; a summary here would be a second
    // compressor rewriting the prefix it caches.
    if zerith_providers::bili::routes(first.as_ref().map_or(client.config(), |c| &c.config)) {
        return Ok(None);
    }
    let limit = first
        .as_ref()
        .and_then(|c| c.config.context_limit)
        .or(client.config().context_limit)
        .or_else(|| {
            zerith_providers::models::context_window(first.as_ref().map_or(model, |c| &c.model))
        });
    // The turn replays more rows on a big window (`agent::run_turn`): this
    // check must look at the same rows, or it passes a history the turn's
    // first step then has to shrink under pressure.
    let history = history.max(1) * (window_of(limit) / DEFAULT_CONTEXT).clamp(1, 8);
    // The comfort cap applies to every conversation; an imported one keeps
    // its own (lower) cap ONLY until Zerith writes its first summary so it
    // stops thrashing every turn once the old dump is summarized.
    let comfort = settings.context.comfort_tokens;
    let imported_needs_first_summary = settings.context.imported_compact_tokens > 0
        && is_imported(store, session_id)
        && !replay_items(&store.history_rows(session_id, history.max(1))?)
            .iter()
            .any(|i| i.summary_row.is_some());
    let imported_cap = if imported_needs_first_summary {
        settings.context.imported_compact_tokens
    } else {
        0
    };
    // A native chat (or an already-summarized imported chat) past the comfort
    // cap: the window line drops to it.
    let limit = match (imported_cap, comfort) {
        (0, c) if c > 0 => Some(
            limit
                .map_or(c, |l| (l as usize).min(c * 100 / threshold_pct.max(1)))
                .min(u32::MAX as usize) as u32,
        ),
        _ => limit,
    };
    let Some((keep, mut hist)) = compaction_needed(
        store,
        session_id,
        history,
        limit,
        threshold_pct,
        imported_cap,
    )?
    else {
        return Ok(None);
    };

    // The main model's accounts (with their login) are the last resort,
    // after every account of the compact/subagent model.
    let log = TurnLog::outside_turn(store, session_id);
    let summarizer = summarizer_for(settings, model, client, model, Some(store));
    let r = summarize_into(
        store,
        session_id,
        &mut hist,
        keep,
        &summarizer,
        cancel,
        &log,
        "auto",
    )
    .map_err(|e| RunError::Provider(ProviderError::Transport(e)))?;
    if let Some(rep) = &r {
        // ponytail: the host path does not know the session's folder; the
        // hook runs in the process's. Pass the workspace if a hook needs it.
        let cwd = std::env::current_dir().unwrap_or_default();
        let done = CompactDone {
            trigger: "auto",
            tokens_before: rep.tokens_before,
            tokens_after: rep.tokens_after,
            summary: Some(rep),
            ..CompactDone::default()
        };
        let log = TurnLog::outside_turn(store, session_id);
        post_compact(settings, &log, session_id, &cwd, &done);
    }
    Ok(r)
}

/// Before a turn: when the `history` rows the turn will replay pass the
/// threshold, the same summary as `/compact` replaces the older ones.
/// `Ok(None)`: below the threshold, or nothing to summarize.
pub fn auto_compact(
    store: &Store,
    session_id: &str,
    history: usize,
    context_limit: Option<u32>,
    summarizer: &dyn Summarizer,
    cancel: &Cancel,
) -> Result<Option<CompactReport>> {
    auto_compact_at(
        store,
        session_id,
        history,
        context_limit,
        AUTO_COMPACT_PCT,
        summarizer,
        cancel,
    )
}

pub fn auto_compact_at(
    store: &Store,
    session_id: &str,
    history: usize,
    context_limit: Option<u32>,
    threshold_pct: usize,
    summarizer: &dyn Summarizer,
    cancel: &Cancel,
) -> Result<Option<CompactReport>> {
    auto_compact_capped(
        store,
        session_id,
        history,
        context_limit,
        threshold_pct,
        0,
        summarizer,
        cancel,
    )
}

/// Whether `session_id` came from another harness (Hermes, Claude Code,
/// Codex): its history was written for that one and is replayed as is.
pub fn is_imported(store: &Store, session_id: &str) -> bool {
    use zerith_sessions::SessionSource as S;
    store
        .session(session_id)
        .ok()
        .flatten()
        .is_some_and(|s| matches!(s.source, S::Hermes | S::ClaudeCode | S::Codex))
}

/// [`auto_compact_at`] with a comfort cap for imported conversations: with
/// `imported_cap > 0` the history is summarized past `imported_cap` tokens
/// (not only past `threshold_pct` of a 1M window, which a chat never
/// reaches), and on the first turn it continues in Zerith (no Zerith summary
/// yet) as soon as it passes a quarter of the cap. The newest
/// `imported_cap / 4` tokens stay verbatim.
///
/// Measured on 2026-11-25: a 326-row Hermes chat replayed ~25k
/// tokens of history on every step of a MikroTik turn, a 34 KB Hermes
/// compaction note and 155 assistant messages among them, with 75% of 1M
/// never in sight. Hermes itself summarizes at 50% of the window
/// (`compression.threshold`, agent/context_compressor.py) and its gateway
/// "hygiene" pass at 85% or 400 messages (gateway/run_turn.py, MIT); this cap
/// is lower on purpose: every step re-sends the history, so a smaller one is
/// faster and cheaper. The price is one summary call and old detail only in
/// the summary. `[context] imported_compact_tokens = 0` turns it off.
fn compaction_needed(
    store: &Store,
    session_id: &str,
    history: usize,
    context_limit: Option<u32>,
    threshold_pct: usize,
    imported_cap: usize,
) -> Result<Option<(usize, History)>> {
    // ponytail: counts the replayed rows only; the system prompt and tool
    // specs (a few k tokens) ride on the margin.
    let rows = store.history_rows(session_id, history.max(1))?;
    let mut hist = History::new(Vec::new(), replay_items(&rows));
    let window_line = window_of(context_limit) * threshold_pct / 100;
    let first_here = !hist.items.iter().any(|i| i.summary_row.is_some());
    let line = match imported_cap {
        0 => window_line,
        cap if first_here => (cap / 4).min(window_line),
        cap => cap.min(window_line),
    };
    // The estimate runs 2-4x under what the provider bills (code, JSON and
    // tool schemas tokenize denser); the session's last measured ratio puts
    // the line in estimate units.
    let scale = store
        .last_token_scale(session_id)
        .ok()
        .flatten()
        .unwrap_or(1.0);
    let line = (line as f64 / scale) as usize;
    if hist.tokens() <= line {
        return Ok(None);
    }
    // The turn runs the same passes on its own replay (`agent::shrink`, in
    // memory, nothing stored): when they bring the history under the line,
    // no summary is paid for.
    hist.cheap_passes(line);
    if hist.tokens() <= line {
        return Ok(None);
    }
    let keep = if imported_cap > 0 {
        imported_cap / 4
    } else {
        0
    };
    // Anti-thrashing guard: after a summary already exists, skip another
    // synchronous compaction if the plan would only reclaim a tiny fraction
    // while still comfortably inside the model's real window.
    let hard_line = (window_line as f64 / scale) as usize;
    if !first_here && hist.tokens() <= hard_line {
        let Some(b) = hist.plan_span(keep) else {
            return Ok(None);
        };
        let span_tokens: usize = hist.items[..b].iter().map(|i| cost(&i.msg)).sum();
        if span_tokens < (line / 4).max(4_000) {
            return Ok(None);
        }
    }
    Ok(Some((keep, hist)))
}

#[allow(clippy::too_many_arguments)]
pub fn auto_compact_capped(
    store: &Store,
    session_id: &str,
    history: usize,
    context_limit: Option<u32>,
    threshold_pct: usize,
    imported_cap: usize,
    summarizer: &dyn Summarizer,
    cancel: &Cancel,
) -> Result<Option<CompactReport>> {
    let Some((keep, _)) = compaction_needed(
        store,
        session_id,
        history,
        context_limit,
        threshold_pct,
        imported_cap,
    )?
    else {
        return Ok(None);
    };
    compact_keep(store, session_id, summarizer, cancel, "auto", keep)
}

/// Stored rows as the model's view, with tool calls and results paired and
/// compacted ranges replaced by their summary.
pub fn replay_items(rows: &[Message]) -> Vec<Item> {
    let summary = |m: &Message| -> Option<(i64, i64, Vec<i64>)> {
        let s = m.raw.as_ref()?.get("summary")?;
        let ids = s["supersedes"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
            .unwrap_or_default();
        Some((s["start_id"].as_i64()?, s["end_id"].as_i64()?, ids))
    };
    let mut superseded: HashSet<i64> = HashSet::new();
    for m in rows {
        if let Some((_, _, ids)) = summary(m) {
            superseded.extend(ids);
        }
    }
    let ranges: Vec<(i64, i64)> = rows
        .iter()
        .filter(|m| !superseded.contains(&m.id))
        .filter_map(|m| summary(m).map(|(lo, hi, _)| (lo, hi)))
        .collect();

    let healed = heal_masked_ids(rows);
    let calls_of = |m: &Message| healed.get(&m.id).cloned().or_else(|| m.tool_calls.clone());

    // Calls that logged into equipment or another machine: their output is
    // replayed with the strict masking, also when it was stored before the
    // pipeline masked it.
    let strict: HashSet<String> = rows
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .filter_map(|m| calls_of(m)?.as_array().cloned())
        .flatten()
        .filter(|c| {
            let args = match &c["arguments"] {
                serde_json::Value::String(s) => serde_json::from_str(s).unwrap_or_default(),
                other => other.clone(),
            };
            zerith_security::is_strict_call(c["name"].as_str().unwrap_or(""), &args)
        })
        .filter_map(|c| c["id"].as_str().map(String::from))
        .collect();

    // Sort key: a summary sits just before the first row it replaced.
    let mut out: Vec<(i64, Item)> = Vec::new();
    for m in rows {
        if let Some((lo, hi, _)) = summary(m) {
            if superseded.contains(&m.id) {
                continue;
            }
            out.push((
                lo * 2 - 1,
                Item {
                    msg: ChatMessage::synthetic_user(m.content.clone()),
                    lo,
                    hi,
                    summary_row: Some(m.id),
                },
            ));
            continue;
        }
        if superseded.contains(&m.id) || ranges.iter().any(|&(lo, hi)| (lo..=hi).contains(&m.id)) {
            continue;
        }
        if let Some(msg) = row_to_chat(m, healed.get(&m.id), &strict) {
            out.push((m.id * 2, Item::row(msg, m.id)));
        }
    }
    out.sort_by_key(|(k, _)| *k);
    pair(out.into_iter().map(|(_, i)| i).collect())
}

/// Tool calls, by row, whose id was stored as `[redacted]`: until 0.5.35 the
/// masking of device calls took a random id for a key. The result rows kept
/// the real one, so each masked call takes back the id of the first unclaimed
/// result of the same tool. Without this the result is dropped as unpaired
/// and Anthropic refuses the whole conversation (HTTP 400) over the id.
fn heal_masked_ids(rows: &[Message]) -> HashMap<i64, serde_json::Value> {
    const MASK: &str = "[redacted]";
    let masked = |c: &serde_json::Value| c["id"].as_str().is_some_and(|i| i.contains(MASK));
    let mut healed = HashMap::new();
    for (at, m) in rows.iter().enumerate() {
        if m.role != Role::Assistant {
            continue;
        }
        let Some(calls) = m.tool_calls.as_ref().and_then(|v| v.as_array()) else {
            continue;
        };
        if !calls.iter().any(masked) {
            continue;
        }
        let mut results: Vec<(&str, &str)> = rows[at + 1..]
            .iter()
            .take_while(|r| r.role != Role::Assistant)
            .filter(|r| r.role == Role::Tool)
            .filter_map(|r| {
                let id = r.tool_calls.as_ref()?["tool_call_id"].as_str()?;
                Some((id, r.tool_name.as_deref().unwrap_or("")))
            })
            .filter(|(id, _)| !calls.iter().any(|c| c["id"] == *id))
            .collect();
        let mut calls = calls.clone();
        for (i, c) in calls.iter_mut().enumerate().filter(|(_, c)| masked(c)) {
            let name = c["name"].as_str().unwrap_or("");
            let id = match results.iter().position(|(_, tool)| *tool == name) {
                Some(p) => results.remove(p).0.to_string(),
                // Never answered: any id does, as long as it is unique.
                None => format!("call_masked_{}_{i}", m.id),
            };
            c["id"] = json!(id);
        }
        healed.insert(m.id, serde_json::Value::Array(calls));
    }
    healed
}

pub(crate) fn is_synthetic_raw(raw: Option<&serde_json::Value>) -> bool {
    let Some(obj) = raw.and_then(|v| v.as_object()) else {
        return false;
    };
    obj.contains_key("tool_context")
        || obj.contains_key("hook_context")
        || obj.contains_key("hook_stop")
        || obj.contains_key("subagents_joined")
        || obj.contains_key("monitor")
        || obj.contains_key("summary")
        || obj.contains_key("dynamic_reminder")
        || obj.contains_key("acp_reanchor")
        || obj.contains_key("cut_resume")
        || obj.contains_key("malformed_resume")
        || obj.contains_key("nudge")
}

/// A line the billion-context proxy writes into the answer stream about a
/// wire-level compaction (`📦 [ACP] Compressed ...`). It is telemetry for the
/// person, not the model's words: replaying it hands the model internal
/// message ranges and turn-integrity warnings, which it then tries to reason
/// about. Keep it in the stored transcript; keep it out of the model context.
fn is_acp_notice_line(line: &str) -> bool {
    let t = line.trim_start();
    let Some(pos) = t.find("[ACP]") else {
        return false;
    };
    // Allow an emoji/decoration before the marker, but not prose: only
    // non-alphanumeric characters may precede it.
    if !t[..pos]
        .chars()
        .all(|c| c.is_whitespace() || !c.is_alphanumeric())
    {
        return false;
    }
    let rest = &t[pos + "[ACP]".len()..];
    rest.contains("Compressed") || rest.contains("Compacted")
}

/// True when the proxy wrote at least one compaction notice in `text`.
pub(crate) fn has_acp_notice(text: &str) -> bool {
    text.contains("[ACP]") && text.lines().any(is_acp_notice_line)
}

/// The same text without the proxy's compaction notices. A message that was
/// only a notice becomes empty; [`row_to_chat`] drops it from the replay.
pub(crate) fn strip_acp_notices(text: &str) -> String {
    if !text.contains("[ACP]") {
        return text.to_string();
    }
    text.lines()
        .filter(|line| !is_acp_notice_line(line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// `healed`: the row's tool calls after [`heal_masked_ids`], when it had any
/// to fix.
fn row_to_chat(
    m: &Message,
    healed: Option<&serde_json::Value>,
    strict: &HashSet<String>,
) -> Option<ChatMessage> {
    match m.role {
        Role::User | Role::System => {
            if m.content.trim().is_empty() {
                return None;
            }
            let role = if m.role == Role::User {
                PRole::User
            } else {
                PRole::System
            };
            // Replayed without the secrets that are certain (vault values,
            // keys): what the user typed for a dev project ("o login de
            // teste é admin/admin123") is meant for the model to use. A
            // password the person typed that is one of those reads as its
            // typed label, which a device tool turns back into the value.
            let synthetic = m.role == Role::User && is_synthetic_raw(m.raw.as_ref());
            let content = if m.role == Role::User && !synthetic {
                zerith_security::redact_typed(&m.content)
            } else {
                zerith_security::redact_exact(&m.content)
            };
            let mut msg = ChatMessage::new(role, content);
            msg.synthetic = synthetic;
            Some(msg)
        }
        Role::Assistant => {
            let calls: Vec<ToolCall> = healed
                .or(m.tool_calls.as_ref())
                .map(zerith_security::redact_calls)
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            // A notice-only assistant row is proxy telemetry. Dropping it is
            // also what keeps the next request valid: an empty assistant
            // message with no calls would be rejected or read as an answer.
            let content = strip_acp_notices(&m.content);
            if content.trim().is_empty() && calls.is_empty() {
                return None;
            }
            Some(ChatMessage::assistant(content, calls))
        }
        // A tool row without its call id (imported, or pre-tool-loop) cannot
        // be paired, and unpaired it reads as a claim nobody made.
        Role::Tool => m
            .tool_calls
            .as_ref()
            .and_then(|v| v["tool_call_id"].as_str())
            // Device output, a remote login's output or a config keep the
            // strict masking (rows stored before the pipeline masked them);
            // the rest loses only the secrets that are certain.
            .map(|id| {
                let text = if strict.contains(id)
                    || zerith_security::looks_like_device_config(&m.content)
                {
                    zerith_security::redact(&m.content)
                } else {
                    zerith_security::redact_exact(&m.content)
                };
                let failed = m
                    .tool_calls
                    .as_ref()
                    .is_some_and(|v| v["is_error"].as_bool() == Some(true));
                if failed {
                    ChatMessage::tool_error(id, text)
                } else {
                    ChatMessage::tool(id, text)
                }
            }),
    }
}

/// Stored rows as provider messages. See [`replay_items`].
pub fn replay(rows: &[Message]) -> Vec<ChatMessage> {
    replay_items(rows).into_iter().map(|i| i.msg).collect()
}

/// Every assistant tool call gets exactly one result right after it; results
/// without a call (the call fell outside the history window) are dropped.
pub(crate) fn pair(items: Vec<Item>) -> Vec<Item> {
    fn close(out: &mut Vec<Item>, open: &mut Vec<String>) {
        for id in open.drain(..) {
            out.push(Item::plain(ChatMessage::tool(id, INTERRUPTED)));
        }
    }
    let mut out = Vec::with_capacity(items.len());
    let mut open: Vec<String> = Vec::new();
    for it in items {
        if it.msg.role == PRole::Tool {
            let id = it.msg.tool_call_id.as_deref().unwrap_or("");
            if let Some(pos) = open.iter().position(|o| o == id) {
                open.remove(pos);
                out.push(it);
            }
            continue;
        }
        close(&mut out, &mut open);
        if it.msg.role == PRole::Assistant {
            open = it.msg.tool_calls.iter().map(|c| c.id.clone()).collect();
        }
        out.push(it);
    }
    close(&mut out, &mut open);
    out
}

#[cfg(test)]
mod routing_tests {
    use super::*;

    #[test]
    fn compact_model_prefers_compact_then_explore_then_fallback() {
        let mut s = zerith_core::Settings::default();
        assert_eq!(compact_model_spec(&s, "main-m"), "main-m");
        s.routing.explore_model = Some("exp-m".into());
        assert_eq!(compact_model_spec(&s, "main-m"), "exp-m");
        s.routing.compact_model = Some("cmp-m".into());
        assert_eq!(compact_model_spec(&s, "main-m"), "cmp-m");
        assert!(SUMMARY_PROMPT.contains("CIDR"));
        assert!(needs_compaction_at(71, Some(100), 70));
        assert!(!needs_compaction_at(70, Some(100), 70));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A remote login's password stored before masking reached the store (a
    /// script's argument, its output) is masked again on replay. What the
    /// person typed comes back as typed: a dev login they hand over is meant
    /// to be used.
    #[test]
    fn an_old_stored_password_is_replayed_masked() {
        let row = |id, role, content: &str, tool_calls| Message {
            id,
            session_id: "s".into(),
            role,
            content: content.into(),
            tool_name: None,
            tool_calls,
            reasoning: None,
            token_count: None,
            created_at: 0,
            raw: None,
        };
        let code = r#"c.connect("10.0.0.1", username="root", password="Zx9fake4471")"#;
        let call = serde_json::json!([{"id": "c1", "name": "execute_code",
            "arguments": serde_json::json!({"code": code}).to_string()}]);
        let rows = vec![
            row(
                1,
                Role::User,
                "no proxmox login root senha Zx9fake4471",
                None,
            ),
            row(2, Role::Assistant, "", Some(call)),
            row(
                3,
                Role::Tool,
                "senha: Zx9fake4471 ok",
                Some(serde_json::json!({"tool_call_id": "c1"})),
            ),
        ];
        let msgs = replay(&rows);
        let wire = |i: usize| serde_json::to_string(&msgs[i]).unwrap();
        assert!(wire(0).contains("Zx9fake4471"), "{}", wire(0));
        assert!(!wire(1).contains("Zx9fake4471"), "{}", wire(1));
        assert!(wire(1).contains("10.0.0.1"), "{}", wire(1));
        assert!(!wire(2).contains("Zx9fake4471"), "{}", wire(2));

        // A local dev database's password, in code the model wrote, stays.
        let code = r#"psycopg2.connect(host="localhost", password="dev123")"#;
        let call = serde_json::json!([{"id": "c2", "name": "execute_code",
            "arguments": serde_json::json!({"code": code}).to_string()}]);
        let rows = vec![row(4, Role::Assistant, "", Some(call))];
        let w = serde_json::to_string(&replay(&rows)).unwrap();
        assert!(w.contains("dev123"), "{w}");
    }

    /// Conversations stored while the masking still ate call ids: the calls
    /// get their results back, and no id repeats or reaches the API invalid.
    #[test]
    fn a_masked_call_id_is_taken_back_from_its_result() {
        let row = |id, role, tool: Option<&str>, content: &str, tool_calls| Message {
            id,
            session_id: "s".into(),
            role,
            content: content.into(),
            tool_name: tool.map(String::from),
            tool_calls: Some(tool_calls),
            reasoning: None,
            token_count: None,
            created_at: 0,
            raw: None,
        };
        let call = |id: &str, name: &str| json!({"id": id, "name": name, "arguments": "{}"});
        let result = |id: &str| json!({"tool_call_id": id});
        let (a, b) = (
            "call_01_L7cYDBCma6NSw6nukZQd5359",
            "call_02_oxeAReTZqnrRBhRypdHs1910",
        );
        let rows = vec![
            row(
                1,
                Role::Assistant,
                None,
                "",
                json!([
                    call("c0", "shell"),
                    call("[redacted]", "terminal_send"),
                    call("[redacted]", "net_connect"),
                    call("[redacted]", "net_connect")
                ]),
            ),
            // Out of order: the tool's name decides, not the position.
            row(2, Role::Tool, Some("net_connect"), "conectado", result(b)),
            row(3, Role::Tool, Some("shell"), "ok", result("c0")),
            row(
                4,
                Role::Tool,
                Some("terminal_send"),
                "password Adm1n@x",
                result(a),
            ),
        ];
        let msgs = replay(&rows);
        let ids: Vec<&str> = msgs[0].tool_calls.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c0", a, b, "call_masked_1_3"]);
        let of = |id: &str| {
            let m = msgs.iter().find(|m| m.tool_call_id.as_deref() == Some(id));
            m.unwrap().content.as_str()
        };
        assert_eq!(of(b), "conectado");
        assert_eq!(of("call_masked_1_3"), INTERRUPTED);
        // Paired again, the device output is masked as a device's.
        assert!(!of(a).contains("Adm1n@x"), "{}", of(a));
    }

    /// The proxy's compaction line is for the transcript, not for the model:
    /// replaying it injects internal ranges and a turn-integrity warning.
    #[test]
    fn acp_compaction_notices_are_not_replayed_to_the_model() {
        let row = |id, role, content: &str| Message {
            id,
            session_id: "s".into(),
            role,
            content: content.into(),
            tool_name: None,
            tool_calls: None,
            reasoning: None,
            token_count: None,
            created_at: 0,
            raw: None,
        };
        let notice = "📦 [ACP] Compressed m02126–m02249 → 1 block(s), ~18617 tokens saved. \
                      Inherited a pre-existing turn-integrity conflict.";
        let rows = vec![
            row(1, Role::Assistant, notice),
            row(2, Role::Assistant, &format!("Trabalho real\n{notice}")),
            row(3, Role::User, "pedido"),
        ];
        let wire = replay(&rows);
        assert_eq!(wire.len(), 2, "{wire:?}");
        assert_eq!(wire[0].content, "Trabalho real");
        assert!(!serde_json::to_string(&wire).unwrap().contains("[ACP]"));
        assert!(has_acp_notice(notice));
        assert!(!has_acp_notice("o modelo falou de [ACP] sem ser aviso"));
        assert_eq!(
            strip_acp_notices("antes\n[ACP] Compressed x → 1 block(s)\ndepois"),
            "antes\ndepois"
        );
    }

    use zerith_sessions::{NewMessage, SessionSource};

    struct Canned;
    impl Summarizer for Canned {
        fn summarize(&self, t: &str, _: &Cancel) -> std::result::Result<String, String> {
            assert!(
                t.contains("pedido 0"),
                "the oldest turn goes to the summary"
            );
            Ok("o usuário pediu 30 coisas".into())
        }
    }

    fn call(id: &str, name: &str, args: &str) -> ChatMessage {
        ChatMessage::assistant(
            "",
            vec![ToolCall {
                id: id.into(),
                name: name.into(),
                arguments: args.into(),
            }],
        )
    }

    #[test]
    fn an_overlapping_reread_keeps_only_the_newest_copy_of_the_read_lines() {
        let body = |from: usize, n: usize| -> String {
            (from..from + n)
                .map(|i| format!("{i}\tline {i} of the file"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut h = items(vec![
            // the oldest read of lines 1-20
            call(
                "r1",
                "read_file",
                r#"{"path":"src/a.rs","offset":1,"limit":20}"#,
            ),
            ChatMessage::tool("r1", body(1, 20)),
            // a shift read of lines 5-10 is new information (not covered later)
            call(
                "r2",
                "read_file",
                r#"{"path":"src/a.rs","offset":5,"limit":6}"#,
            ),
            ChatMessage::tool("r2", body(5, 6)),
            // lines 1-4 and 11-20 are read again together with 21-40
            call(
                "r3",
                "read_file",
                r#"{"path":"src/a.rs","offset":1,"limit":40}"#,
            ),
            ChatMessage::tool("r3", body(1, 40)),
            // a read with new lines (41-60) is untouched
            call(
                "r4",
                "read_file",
                r#"{"path":"src/a.rs","offset":41,"limit":20}"#,
            ),
            ChatMessage::tool("r4", body(41, 20)),
            // a short read below the threshold is left alone
            call(
                "rb1",
                "read_file",
                r#"{"path":"src/b.rs","offset":1,"limit":3}"#,
            ),
            ChatMessage::tool("rb1", body(1, 3)),
            call(
                "rb2",
                "read_file",
                r#"{"path":"src/b.rs","offset":1,"limit":3}"#,
            ),
            ChatMessage::tool("rb2", body(1, 3)),
        ]);
        let n = h.dedupe_reads();
        assert_eq!(n, 1, "only r1 is fully contained in later copies");
        let contents: Vec<&str> = h.items.iter().map(|i| i.msg.content.as_str()).collect();
        assert!(
            contents[1].contains("the same 20 lines of a.rs"),
            "old copy 1-20 becomes one pointer: {}",
            contents[1]
        );
        assert!(!contents[1].contains("line 1 of the file"), "body is gone");
        assert!(
            contents[3].contains("line 10 of the file"),
            "r2 stays whole"
        );
        assert!(
            contents[5].contains("line 39 of the file"),
            "the wide copy stays whole"
        );
        assert!(
            contents[7].contains("line 60 of the file"),
            "read with new lines untouched"
        );
        assert!(
            contents[11].contains("line 3 of the file"),
            "short read untouched"
        );
        // Running again is a no-op.
        assert_eq!(h.dedupe_reads(), 0);
    }

    #[test]
    fn an_old_read_split_across_two_later_ones_is_still_a_pointer() {
        let body = |from: usize, n: usize| -> String {
            (from..from + n)
                .map(|i| format!("{i}\tline {i} of the file"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut h = items(vec![
            call("a", "read_file", r#"{"path":"f.rs","offset":1,"limit":20}"#),
            ChatMessage::tool("a", body(1, 20)),
            call("b", "read_file", r#"{"path":"f.rs","offset":1,"limit":10}"#),
            ChatMessage::tool("b", body(1, 10)),
            call(
                "c",
                "read_file",
                r#"{"path":"f.rs","offset":11,"limit":10}"#,
            ),
            ChatMessage::tool("c", body(11, 10)),
        ]);
        assert_eq!(h.dedupe_reads(), 1);
        assert!(h.items[1].msg.content.contains("the same 20 lines of f.rs"));
        assert!(h.items[3].msg.content.contains("line 9 of the file"));
        assert!(h.items[5].msg.content.contains("line 20 of the file"));
    }

    #[test]
    fn the_same_read_twice_with_full_offset_is_caught_by_dedupe_tools() {
        let content = (1..=20)
            .map(|i| format!("{i}\tconteúdo {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let read = r#"{"path":"/tmp/a.txt","offset":1,"limit":20}"#;
        let mut h = items(vec![
            call("x1", "read_file", read),
            ChatMessage::tool("x1", content.clone()),
            call("x2", "read_file", read),
            ChatMessage::tool("x2", content),
        ]);
        // dedupe_tools already points the second copy at the first (identical
        // args); dedupe_reads must not double-count the already-replaced one.
        assert_eq!(h.dedupe_tools(), 1);
        assert_eq!(h.dedupe_reads(), 0);
    }

    fn items(msgs: Vec<ChatMessage>) -> History {
        History::new(Vec::new(), msgs.into_iter().map(Item::plain).collect())
    }

    /// Synthetic notes (budget, loop warning) arrive late in a long turn; the
    /// person's task, before them, must stay in the kept tail and never be
    /// dropped.
    #[test]
    fn the_users_task_survives_synthetic_notes_after_it() {
        let big = || "x".repeat(4000);
        let mut h = items(vec![
            ChatMessage::user(format!("antigo {}", big())),
            ChatMessage::assistant(big(), vec![]),
            ChatMessage::user("TAREFA: refatore o módulo X"),
            ChatMessage::assistant(big(), vec![]),
            ChatMessage::synthetic_user("[orçamento: passo 80]"),
            ChatMessage::assistant(big(), vec![]),
            ChatMessage::synthetic_user("[aviso de loop]"),
        ]);
        let b = h.plan_span(10).unwrap();
        assert!(
            b <= 2,
            "the task at 2 must stay out of the span, cut at {b}"
        );
        h.drop_oldest(1);
        assert!(h.items.iter().any(|i| i.msg.content.starts_with("TAREFA")));
    }

    /// A 100-step run after one "continue": with only a summary before it,
    /// nothing was summarizable and every shrink fell back to cutting tool
    /// results. Now the turn's own older steps are summarized, the request
    /// quoted verbatim, the newest steps kept, a call never split from its
    /// result; and the next shrink, with the request inside a summary, can
    /// still summarize again.
    #[test]
    fn a_long_turn_summarizes_its_own_older_steps() {
        let big = || "x".repeat(4000);
        let summary = || Item {
            msg: ChatMessage::synthetic_user(format!("{SUMMARY_HEADER}\nresumo antigo")),
            lo: 1,
            hi: 5,
            summary_row: Some(9),
        };
        let mut v = vec![
            summary(),
            Item::plain(ChatMessage::user("TAREFA: ligar o tráfego")),
        ];
        for n in 0..10 {
            v.push(Item::plain(call(&format!("c{n}"), "read_file", "{}")));
            v.push(Item::plain(ChatMessage::tool(format!("c{n}"), big())));
        }
        let h = History::new(Vec::new(), v.clone());
        let b = h.plan_span(3000).unwrap();
        assert!(b > 2, "the turn's older steps go too, cut at {b}");
        assert!(b < h.items.len(), "the newest steps stay");
        assert_eq!(h.items[b].msg.role, PRole::Assistant);
        assert!(user_quotes(&h.items[..b], 10_000).contains("> TAREFA: ligar o tráfego"));

        // After that summary the request lives in it: the turn can shrink again.
        let mut again = vec![summary()];
        again.extend(v[b..].iter().cloned());
        for n in 10..20 {
            again.push(Item::plain(call(&format!("c{n}"), "read_file", "{}")));
            again.push(Item::plain(ChatMessage::tool(format!("c{n}"), big())));
        }
        let h = History::new(Vec::new(), again);
        let b = h.plan_span(3000).unwrap();
        assert!(
            b > 1 && h.items[b].msg.role == PRole::Assistant,
            "cut at {b}"
        );

        // A turn that fits in `keep` stays whole: nothing to summarize here.
        let short = History::new(
            Vec::new(),
            vec![
                summary(),
                Item::plain(ChatMessage::user("TAREFA")),
                Item::plain(call("c0", "read_file", "{}")),
                Item::plain(ChatMessage::tool("c0", "ok")),
            ],
        );
        assert_eq!(short.plan_span(3000), None);
    }

    /// The newest summary is all that is left of the turns it replaced. With
    /// the prompt right after it, the old cut drained `..1` and dropped the
    /// summary itself, so the model got no summary at all.
    #[test]
    fn drop_oldest_never_takes_the_summary_with_it() {
        let summary = || Item {
            msg: ChatMessage::synthetic_user(format!("{SUMMARY_HEADER}\nresumo antigo")),
            lo: 1,
            hi: 5,
            summary_row: Some(9),
        };
        let mut h = History::new(
            Vec::new(),
            vec![summary(), Item::plain(ChatMessage::user("PERGUNTA FINAL"))],
        );
        assert_eq!(h.drop_oldest(1), 0, "nothing droppable but the summary");
        assert_eq!(h.items.len(), 2);
        assert!(h.items[0].msg.content.starts_with(SUMMARY_HEADER));
        assert_eq!(h.items[1].msg.content, "PERGUNTA FINAL");

        // A whole old turn between them goes; the summary and the prompt stay.
        let big = "x".repeat(4000);
        let mut h = History::new(
            Vec::new(),
            vec![
                summary(),
                Item::plain(ChatMessage::user(format!("antiga {big}"))),
                Item::plain(ChatMessage::assistant(big.clone(), vec![])),
                Item::plain(ChatMessage::user("PERGUNTA FINAL")),
            ],
        );
        assert_eq!(h.drop_oldest(1), 2);
        assert_eq!(h.items.len(), 2);
        assert!(h.items[0].msg.content.starts_with(SUMMARY_HEADER));
        assert_eq!(h.items[1].msg.content, "PERGUNTA FINAL");
    }

    /// Only skills whose text the model still has count as loaded: a whole
    /// `skill` result and a device body `net_connect` attached do; a result
    /// pruned, demoted or summarized away does not.
    #[test]
    fn only_skills_still_in_context_count_as_loaded() {
        let body = format!("# Proxmox\n{}", "passo seguro\n".repeat(40));
        let h = items(vec![
            call("a", "skill", r#"{"name":"proxmox-ve-ops"}"#),
            ChatMessage::tool("a", body.clone()),
            call("b", "skill", r#"{"name":"mudanca-segura"}"#),
            ChatMessage::tool("b", DROPPED),
            call("c", "skill", r#"{"name":"linux-vps-remote-admin"}"#),
            ChatMessage::tool(
                "c",
                "[old output of skill ({\"name\":\"linux-vps-remote-admin\"}) removed, 40 lines: # Linux…]",
            ),
            call("d", "net_connect", r#"{"device":"mk1"}"#),
            ChatMessage::tool(
                "d",
                format!("conectado\n[corpo da skill do equipamento: mikrotik-routeros-cli]\n{body}"),
            ),
        ]);
        let mut got: Vec<String> = h.skills_in_context().into_iter().collect();
        got.sort();
        assert_eq!(got, ["mikrotik-routeros-cli", "proxmox-ve-ops"]);
    }

    /// A screenshot a tool attached mid-turn is a user message the provider
    /// must load, but not the person's: the drop phase keeps the whole turn
    /// from the person's prompt on, the summary does not quote the image
    /// line as their words, and the transcript calls it a note.
    #[test]
    fn a_tool_screenshot_is_not_the_persons_latest_message() {
        let big = "x".repeat(4000);
        let shot = format!(
            "{} png, 80 KB: ![imagem](<C:/shots/1.png>)",
            zerith_tools::IMAGE_MARKER
        );
        let mut h = History::new(
            Vec::new(),
            vec![
                Item {
                    msg: ChatMessage::synthetic_user(format!("{SUMMARY_HEADER}\nresumo")),
                    lo: 1,
                    hi: 5,
                    summary_row: Some(9),
                },
                Item::plain(ChatMessage::user("faça o deploy na VM")),
                Item::plain(ChatMessage::assistant(
                    format!("chave e usuário {big}"),
                    vec![],
                )),
                Item::plain(ChatMessage::synthetic_user("[orçamento: passo 150 de 300]")),
                Item::plain(ChatMessage::assistant(big.clone(), vec![])),
                Item::plain(ChatMessage::user(shot.clone())),
                Item::plain(ChatMessage::assistant(big.clone(), vec![])),
            ],
        );
        assert_eq!(h.last_real_user(), Some(1));
        assert_eq!(h.drop_oldest(1), 0, "the turn's own steps stay");
        assert_eq!(h.items.len(), 7);

        let quotes = user_quotes(&h.items, 6_000);
        assert!(quotes.contains("faça o deploy na VM"));
        assert!(!quotes.contains("imagem"), "{quotes}");
        let t = transcript(&h.items);
        assert!(t.contains(&format!("[note] {shot}")), "{t}");
        assert!(t.contains("[person] faça o deploy na VM"), "{t}");
    }

    /// The same `show running-config` twice: the older copy becomes the
    /// marker, the newer stays; a different command or a short output is
    /// left alone, and nothing but tool bodies changes.
    #[test]
    fn identical_tool_results_keep_only_the_newest_copy() {
        let run = format!("hostname r1\n{}", "interface x\n".repeat(50));
        let args = r#"{"command":"show running-config"}"#;
        let mut h = items(vec![
            ChatMessage::user("veja o r1"),
            call("a", "ssh", args),
            ChatMessage::tool("a", run.clone()),
            call("b", "ssh", r#"{"command":"show version"}"#),
            ChatMessage::tool("b", run.clone()),
            call("c", "ssh", args),
            ChatMessage::tool("c", "ok"),
            call("d", "ssh", args),
            ChatMessage::tool("d", run.clone()),
            ChatMessage::assistant("pronto", vec![]),
        ]);
        let before: Vec<ChatMessage> = h.items.iter().map(|i| i.msg.clone()).collect();
        assert_eq!(h.dedupe_tools(), 1);
        assert_eq!(h.items[2].msg.content, DUPLICATE);
        assert_eq!(h.items[4].msg.content, run, "other arguments: not a copy");
        assert_eq!(h.items[8].msg.content, run, "the newest copy stays");
        for (a, b) in before.iter().zip(&h.items) {
            assert_eq!(a.role, b.msg.role);
            assert_eq!(a.tool_call_id, b.msg.tool_call_id);
            assert_eq!(a.tool_calls, b.msg.tool_calls);
            if a.role != PRole::Tool {
                assert_eq!(a.content, b.msg.content);
            }
        }
    }

    /// The person's words ride under the summary verbatim, newest first
    /// within the budget, and a later summary carries the earlier quotes;
    /// the summarizer gets the previous summary to update, not rewrite.
    #[test]
    fn the_persons_words_survive_a_summary_verbatim() {
        let item = |msg: ChatMessage| Item {
            msg,
            lo: 1,
            hi: 1,
            summary_row: None,
        };
        let span = vec![
            item(ChatMessage::user(
                "não mexa no NE20 fora da janela das 2h às 4h",
            )),
            item(ChatMessage::assistant("ok", vec![])),
            item(ChatMessage::synthetic_user("[nota interna do loop]")),
            item(ChatMessage::user("agora veja a porta 1/3")),
        ];
        let q = user_quotes(&span, 6_000);
        assert!(q.contains(QUOTES_HEADER), "{q}");
        assert!(q.contains("> não mexa no NE20 fora da janela das 2h às 4h"));
        assert!(
            q.find("NE20").unwrap() < q.find("porta 1/3").unwrap(),
            "in order"
        );
        assert!(
            !q.contains("nota interna"),
            "synthetic notes are not the person"
        );
        // A tight budget keeps the newest, not the oldest.
        let tight = user_quotes(&span, 30);
        assert!(
            tight.contains("porta 1/3") && !tight.contains("NE20"),
            "{tight}"
        );

        // A second summary: the earlier one's quotes come along.
        let earlier = Item {
            msg: ChatMessage::synthetic_user(format!("{SUMMARY_HEADER}\nresumo{q}")),
            lo: 1,
            hi: 4,
            summary_row: Some(9),
        };
        let next = vec![earlier, item(ChatMessage::user("e o BGP?"))];
        let q2 = user_quotes(&next, 6_000);
        assert!(q2.contains("NE20") && q2.contains("e o BGP?"), "{q2}");
        let t = transcript(&next);
        assert!(t.starts_with("[previous summary]\n"), "{t}");
        assert!(
            SUMMARY_PROMPT.contains("## Next move") && SUMMARY_PROMPT.contains("commit confirmed")
        );
    }

    /// One long chat: a summary folded a delivered ten-bug review into a line
    /// while the parent still worked from it. The reports ride under the
    /// summary word for word (their own `## ` headings intact), a later
    /// summary carries them, and what does not fit is named.
    #[test]
    fn delivered_subagent_reports_survive_a_summary_verbatim() {
        let item = |msg: ChatMessage| Item {
            msg,
            lo: 1,
            hi: 1,
            summary_row: None,
        };
        let report = "[Subagente em segundo plano terminou (mensagem automática do Zerith).]\n\n## sub-2 (review: mapa)\nEstado: concluído\n\n## Bugs\n1. clique abre a tela errada\n2. ícone gigante\n\n## sub-3 (general: servidor)\nEstado: parcial";
        let span = vec![
            item(ChatMessage::user("revise o mapa")),
            item(ChatMessage::synthetic_user(report)),
            item(ChatMessage::assistant("corrijo os 2", vec![])),
        ];
        let r = child_reports(&span, 12_000);
        assert!(r.contains(REPORTS_HEADER), "{r}");
        assert!(
            r.contains("## Bugs\n1. clique abre a tela errada\n2. ícone gigante"),
            "{r}"
        );
        assert!(
            r.find("sub-2").unwrap() < r.find("sub-3").unwrap(),
            "in order"
        );
        assert!(
            !user_quotes(&span, 6_000).contains("Bugs"),
            "a report is not the person"
        );

        let earlier = Item {
            msg: ChatMessage::synthetic_user(format!("{SUMMARY_HEADER}\nresumo{r}")),
            lo: 1,
            hi: 3,
            summary_row: Some(9),
        };
        let carried = child_reports(&[earlier], 12_000);
        assert!(
            carried.contains("2. ícone gigante") && carried.contains("sub-3"),
            "{carried}"
        );

        let tight = child_reports(&span, 60);
        assert!(
            tight.contains("sub-3 (general") && !tight.contains("## Bugs"),
            "{tight}"
        );
        assert!(tight.contains("sem espaço aqui: sub-2"), "{tight}");
    }

    /// One long task (a subagent): every step adds results, the older ones
    /// are already cut. The prune never reaches the results of the step that
    /// just ran nor the newest few, so what is left over the budget goes to
    /// the summary instead of blinding the model.
    #[test]
    fn the_prune_never_takes_the_results_the_model_has_not_read() {
        let mut msgs = vec![ChatMessage::user("redesenhe o mapa")];
        for i in 0..12 {
            let id = format!("t{i}");
            msgs.push(call(&id, "read_file", &format!(r#"{{"path":"f{i}.tsx"}}"#)));
            msgs.push(ChatMessage::tool(
                &id,
                format!("conteudo {i}\n{}", "z".repeat(4_000)),
            ));
        }
        // The step that just ran: a trivial echo, unread.
        msgs.push(call("echo", "shell", r#"{"command":"echo ok"}"#));
        msgs.push(ChatMessage::tool("echo", "exit 0\n--- stdout\nok"));
        let mut h = items(msgs);
        let n = h.items.len();

        // A budget nothing can meet: older results go, the tail stays.
        h.prune_tools(10);
        assert_eq!(h.items[n - 1].msg.content, "exit 0\n--- stdout\nok");
        let whole = h
            .items
            .iter()
            .filter(|i| i.msg.role == PRole::Tool && i.msg.content.starts_with("conteudo"))
            .count();
        assert_eq!(
            whole,
            PRUNE_KEEP_RESULTS - 1,
            "the newest results stay whole"
        );
        assert!(h.items[2]
            .msg
            .content
            .starts_with("[old output of read_file"));
        assert!(h.tokens() > 10, "the rest is left for the summary");

        // Again and again, step after step: the tail is never taken.
        for _ in 0..3 {
            h.prune_tools(10);
        }
        assert_eq!(h.items[n - 1].msg.content, "exit 0\n--- stdout\nok");
        assert!(h.items[n - 3].msg.content.starts_with("conteudo 11"));
        assert_eq!(pair(h.items.clone()).len(), h.items.len(), "pairing intact");
    }

    /// Old big results become one line naming the call and the spill file;
    /// the protected tail, the current turn and small results stay whole.
    #[test]
    fn old_big_results_are_demoted_outside_the_protected_tail() {
        let big = |tag: &str| format!("{tag} primeira linha\n{}", "y".repeat(8_000));
        let spilled = format!(
            "{}\n\n[saída completa: C:/spill/s1/a-1.txt (900 linhas), meio omitido; use read_file]",
            big("cabeça")
        );
        let mut h = items(vec![
            ChatMessage::user("primeiro"),
            call("a", "shell", r#"{"command":"cat log"}"#),
            ChatMessage::tool("a", spilled),
            call("b", "read_file", r#"{"path":"x.rs"}"#),
            ChatMessage::tool("b", "curto"),
            ChatMessage::assistant("li", vec![]),
            ChatMessage::user("segundo"),
            call("c", "read_file", r#"{"path":"y.rs"}"#),
            ChatMessage::tool("c", big("meio")),
            ChatMessage::assistant("li", vec![]),
            ChatMessage::user("agora"),
            call("d", "read_file", r#"{"path":"z.rs"}"#),
            ChatMessage::tool("d", big("atual")),
        ]);
        // A tail of ~5k tokens protects the second turn's result too.
        assert_eq!(h.demote_old_tools(5_000), 1);
        let line = &h.items[2].msg.content;
        assert!(
            line.starts_with(
                r#"[old output of shell ({"command":"cat log"}) removed, 4 lines: cabeça primeira linha…"#
            ),
            "{line}"
        );
        assert!(
            line.ends_with("; full output in C:/spill/s1/a-1.txt]"),
            "{line}"
        );
        assert_eq!(h.items[4].msg.content, "curto");
        assert!(h.items[8].msg.content.starts_with("meio"));
        // No protected tokens: only the current turn (from the last real
        // user message on) is kept.
        assert_eq!(h.demote_old_tools(0), 1);
        assert!(h.items[8]
            .msg
            .content
            .starts_with("[old output of read_file"));
        assert!(h.items[12].msg.content.starts_with("atual"));
        assert_eq!(pair(h.items.clone()).len(), h.items.len(), "pairing intact");
    }

    /// Repeated big reads push the history past the line, but the cheap
    /// passes bring it back under: the summarizer is never called.
    #[test]
    fn the_summary_is_skipped_when_the_cheap_passes_are_enough() {
        struct Never;
        impl Summarizer for Never {
            fn summarize(&self, _: &str, _: &Cancel) -> std::result::Result<String, String> {
                panic!("cheap passes were enough: no summary");
            }
        }
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("barata", SessionSource::Native)
            .unwrap()
            .id;
        let out = "linha de config\n".repeat(1_500); // ~6k tokens
        for i in 0..12 {
            store
                .append(&sid, &NewMessage::new(Role::User, format!("pedido {i}")))
                .unwrap();
            let id = format!("c{i}");
            store
                .append(
                    &sid,
                    &NewMessage {
                        tool_calls: Some(json!([{"id": id, "name": "read_file",
                                                  "arguments": format!(r#"{{"path":"f{i}"}}"#)}])),
                        ..NewMessage::new(Role::Assistant, "")
                    },
                )
                .unwrap();
            store
                .append(
                    &sid,
                    &NewMessage {
                        tool_name: Some("read_file".into()),
                        tool_calls: Some(json!({"tool_call_id": id})),
                        ..NewMessage::new(Role::Tool, out.clone())
                    },
                )
                .unwrap();
        }
        // ~72k tokens against a 64k window: past 75%.
        let r = auto_compact(&store, &sid, 100, Some(64_000), &Never, &Cancel::default());
        assert!(r.unwrap().is_none());
        assert!(!store.has_open_compaction(&sid).unwrap());
    }

    #[test]
    fn an_image_in_history_costs_like_an_image_not_like_its_path() {
        let plain = ChatMessage::user("veja");
        let shot = ChatMessage::user("veja\n![tela](C:/a/b.png)");
        assert!(cost(&shot) - cost(&plain) >= IMAGE_TOKENS);
        // a path the assistant merely mentions is text
        let said = ChatMessage::assistant("![tela](C:/a/b.png)", vec![]);
        assert!(cost(&said) < 20);
    }

    #[test]
    fn the_threshold_is_three_quarters_of_the_window() {
        assert!(!needs_compaction(75_000, Some(100_000)));
        assert!(needs_compaction(75_001, Some(100_000)));
        // no window known: 128k
        assert!(!needs_compaction(96_000, None));
        assert!(needs_compaction(96_001, None));
        assert!(needs_compaction(96_001, Some(0)), "0 means unknown");
    }

    /// A long history crosses the line: one summary row replaces every turn
    /// but the last, and the next replay shows it in their place.
    #[test]
    fn a_long_history_is_summarized_before_the_turn() {
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("longa", SessionSource::Native)
            .unwrap()
            .id;
        let filler = "x".repeat(4_000); // ~1000 tokens per message
        for i in 0..30 {
            store
                .append(
                    &sid,
                    &NewMessage::new(Role::User, format!("pedido {i} {filler}")),
                )
                .unwrap();
            store
                .append(
                    &sid,
                    &NewMessage::new(Role::Assistant, format!("feito {i} {filler}")),
                )
                .unwrap();
        }
        let c = Cancel::default();
        // 60 messages ~ 60k tokens: under 75% of 128k, nothing happens
        assert!(auto_compact(&store, &sid, 100, None, &Canned, &c)
            .unwrap()
            .is_none());
        // a 64k window: over the line
        let r = auto_compact(&store, &sid, 100, Some(64_000), &Canned, &c)
            .unwrap()
            .expect("the trigger fires");
        assert_eq!(r.summarized, 58, "everything before the last user message");
        assert!(r.tokens_after < r.tokens_before / 10);
        let replay = replay(&store.recent_messages(&sid, 500).unwrap());
        assert_eq!(replay.len(), 3, "summary + last prompt + last answer");
        assert!(replay[0].content.starts_with(SUMMARY_HEADER));
        assert!(replay[1].content.starts_with("pedido 29"));
        // and the history now fits: no second summary on the next turn
        assert!(auto_compact(&store, &sid, 100, Some(64_000), &Canned, &c)
            .unwrap()
            .is_none());
    }

    /// A Hermes chat shaped like the 2026-11-25 one (20 prompts,
    /// a 34 KB compaction note, ~150 tool rounds): on a 1M window the 75%
    /// line never fires; as an imported session it is summarized on the
    /// first turn here, keeping the newest 10k tokens verbatim, and then only
    /// past the 40k cap. A native session of the same shape is left alone.
    #[test]
    fn an_imported_chat_is_summarized_on_its_first_turn_here() {
        struct Any;
        impl Summarizer for Any {
            fn summarize(&self, _: &str, _: &Cancel) -> std::result::Result<String, String> {
                Ok("resumo do Hermes".into())
            }
        }
        let fill = |store: &Store, sid: &str| {
            let note = format!("[CONTEXT COMPACTION] {}", "nota ".repeat(6_900));
            store
                .append(sid, &NewMessage::new(Role::User, note))
                .unwrap();
            let out = "linha de saída do roteador\n".repeat(55); // ~1.5 KB
            for turn in 0..20 {
                store
                    .append(sid, &NewMessage::new(Role::User, format!("pedido {turn}")))
                    .unwrap();
                for k in 0..7 {
                    let id = format!("c{turn}-{k}");
                    store
                        .append(
                            sid,
                            &NewMessage {
                                tool_calls: Some(json!([{"id": id, "name": "terminal",
                                    "arguments": format!(r#"{{"command":"cmd {turn} {k}"}}"#)}])),
                                ..NewMessage::new(Role::Assistant, "verificando")
                            },
                        )
                        .unwrap();
                    store
                        .append(
                            sid,
                            &NewMessage {
                                tool_name: Some("terminal".into()),
                                tool_calls: Some(json!({"tool_call_id": id})),
                                ..NewMessage::new(Role::Tool, format!("{turn}-{k}\n{out}"))
                            },
                        )
                        .unwrap();
                }
                store
                    .append(
                        sid,
                        &NewMessage::new(Role::Assistant, format!("feito {turn}")),
                    )
                    .unwrap();
            }
        };
        let tokens = |store: &Store, sid: &str| {
            History::new(
                Vec::new(),
                replay_items(&store.history_rows(sid, 40).unwrap()),
            )
            .tokens()
        };
        let c = Cancel::default();
        let store = Store::open_in_memory().unwrap();
        let native = store.create_session("n", SessionSource::Native).unwrap().id;
        fill(&store, &native);
        let hermes = store.create_session("h", SessionSource::Hermes).unwrap().id;
        fill(&store, &hermes);
        assert!(!is_imported(&store, &native) && is_imported(&store, &hermes));
        let before = tokens(&store, &hermes);
        assert!(before > 40_000, "{before}");
        let at = |sid: &str, cap| {
            auto_compact_capped(&store, sid, 40, Some(1_000_000), 75, cap, &Any, &c).unwrap()
        };
        assert!(at(&native, 0).is_none(), "75% of 1M is far away");
        let r = at(&hermes, 40_000).expect("first turn here: summarized");
        let after = tokens(&store, &hermes);
        println!("importada: {before} → {after} tokens de histórico");
        assert!(after < 12_000, "{after}");
        assert!(after > 1_000, "the newest rounds stay verbatim: {after}");
        assert_eq!(r.tokens_after, after);
        // Summarized once: the next turn is under the 40k cap.
        assert!(at(&hermes, 40_000).is_none());
        // Off: an imported chat behaves like a native one.
        let other = store
            .create_session("h2", SessionSource::Hermes)
            .unwrap()
            .id;
        fill(&store, &other);
        assert!(at(&other, 0).is_none());
    }

    #[test]
    fn imported_session_does_not_thrash_after_first_summary() {
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("hermes-thrash", SessionSource::Hermes)
            .unwrap()
            .id;
        let big = "a".repeat(24_000);
        for _ in 0..8 {
            store
                .append(&sid, &NewMessage::new(Role::User, "go"))
                .unwrap();
            store
                .append(&sid, &NewMessage::new(Role::Assistant, &big))
                .unwrap();
        }
        let c = Cancel::default();
        let mut pcfg =
            zerith_providers::ProviderConfig::new(zerith_providers::ProviderKind::OpenAi)
                .with_key("dummy")
                .with_model("deepseek-v4.1-flash");
        pcfg.base_url = "http://127.0.0.1:9/v1".into();
        let client = Client::new(pcfg).unwrap();
        let settings = zerith_core::Settings::default();
        // Seed a Zerith summary row so `!first_here` holds.
        let rows = store.history_rows(&sid, 40).unwrap();
        let first_id = rows[0].id;
        let second_id = rows[1].id;
        store
            .append(
                &sid,
                &NewMessage {
                    raw: Some(json!({
                        "summary": {
                            "start_id": first_id,
                            "end_id": second_id,
                            "supersedes": []
                        }
                    })),
                    ..NewMessage::new(Role::User, format!("{SUMMARY_HEADER}\nresumo"))
                },
            )
            .unwrap();
        // Remaining history is ~42k estimated tokens (over imported_compact_tokens=40k,
        // way below comfort_tokens=200k). After the first Zerith summary it must NOT
        // trigger another compaction on every turn.
        assert!(auto_compact_routed_at(
            &store,
            &settings,
            &client,
            &sid,
            "deepseek-v4.1-flash",
            40,
            75,
            &c
        )
        .unwrap()
        .is_none());
        // Anti-thrashing guard inside compaction_needed: when a summary already
        // exists and the planned span is smaller than line/4, skip compaction.
        let small = store
            .create_session("small-thrash", SessionSource::Native)
            .unwrap()
            .id;
        for _ in 0..4 {
            store
                .append(&small, &NewMessage::new(Role::User, "p"))
                .unwrap();
            store
                .append(&small, &NewMessage::new(Role::Assistant, "r".repeat(2_000)))
                .unwrap();
        }
        let srows = store.history_rows(&small, 40).unwrap();
        store
            .append(
                &small,
                &NewMessage {
                    raw: Some(json!({
                        "summary": {
                            "start_id": srows[0].id,
                            "end_id": srows[1].id,
                            "supersedes": []
                        }
                    })),
                    ..NewMessage::new(Role::User, format!("{SUMMARY_HEADER}\nresumo"))
                },
            )
            .unwrap();
        assert!(
            compaction_needed(&store, &small, 40, Some(64_000), 75, 10_000)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn replayed_synthetic_user_rows_preserve_synthetic_flag() {
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("syn", zerith_sessions::SessionSource::Native)
            .unwrap()
            .id;
        store
            .append(&sid, &NewMessage::new(Role::User, "real ![a](x.png)"))
            .unwrap();
        store
            .append(
                &sid,
                &NewMessage {
                    raw: Some(json!({"steer": true})),
                    ..NewMessage::new(Role::User, "steer ![b](y.png)")
                },
            )
            .unwrap();
        for key in [
            "tool_context",
            "hook_context",
            "hook_stop",
            "subagents_joined",
            "monitor",
            "dynamic_reminder",
        ] {
            store
                .append(
                    &sid,
                    &NewMessage {
                        raw: Some(json!({ key: true })),
                        ..NewMessage::new(Role::User, format!("{key} ![s](secret.png)"))
                    },
                )
                .unwrap();
        }
        store
            .append(
                &sid,
                &NewMessage {
                    raw: Some(
                        json!({"summary": {"start_id": 999, "end_id": 1000, "supersedes": []}}),
                    ),
                    ..NewMessage::new(Role::User, "summary ![s](secret.png)")
                },
            )
            .unwrap();

        let replayed = replay(&store.recent_messages(&sid, 50).unwrap());
        assert_eq!(replayed.len(), 9);
        assert!(
            !replayed[0].synthetic,
            "plain user message is not synthetic"
        );
        assert!(
            !replayed[1].synthetic,
            "steer user message is not synthetic"
        );
        for m in &replayed[2..] {
            assert!(m.synthetic, "synthetic row must remain synthetic: {m:?}");
        }
    }

    #[test]
    fn third_compaction_ignores_summary_superseded_by_newer_one() {
        struct Count(std::cell::Cell<usize>);
        impl Summarizer for Count {
            fn summarize(&self, _: &str, _: &Cancel) -> std::result::Result<String, String> {
                self.0.set(self.0.get() + 1);
                Ok(format!("resumo {}", self.0.get()))
            }
        }
        let store = Store::open_in_memory().unwrap();
        let sid = store
            .create_session("3x", SessionSource::Native)
            .unwrap()
            .id;
        let sum = Count(std::cell::Cell::new(0));
        let c = Cancel::default();
        for round in 0..3 {
            for i in 0..3 {
                store
                    .append(&sid, &NewMessage::new(Role::User, format!("p{round}-{i}")))
                    .unwrap();
                store
                    .append(
                        &sid,
                        &NewMessage::new(Role::Assistant, format!("r{round}-{i}")),
                    )
                    .unwrap();
            }
            let r = compact_with(&store, &sid, &sum, &c, "manual").unwrap();
            assert!(r.is_some(), "compaction {round} must store a summary");
        }
        assert_eq!(sum.0.get(), 3);
    }

    /// A session of `n` exchanges, and its history as the turn holds it.
    fn exchanges(n: usize) -> (Store, String, History) {
        let store = Store::open_in_memory().unwrap();
        let sid = store.create_session("p", SessionSource::Native).unwrap().id;
        for i in 0..n {
            store
                .append(&sid, &NewMessage::new(Role::User, format!("pedido {i}")))
                .unwrap();
            store
                .append(
                    &sid,
                    &NewMessage::new(Role::Assistant, format!("feito {i} {}", "x".repeat(800))),
                )
                .unwrap();
        }
        let hist = History::new(
            Vec::new(),
            replay_items(&store.recent_messages(&sid, 100).unwrap()),
        );
        (store, sid, hist)
    }

    /// Written ahead, the summary is stored when the cut comes, with no new
    /// call, and what the turn added meanwhile stays verbatim.
    #[test]
    fn a_prefired_summary_is_stored_without_a_new_call() {
        let (store, sid, mut hist) = exchanges(6);
        let mut pre = Prefire::default();
        let span = pre.start(&hist, 0, |t, _| {
            assert!(t.contains("pedido 0") && !t.contains("pedido 5"), "{t}");
            Ok("resumo escrito antes".into())
        });
        assert!(span.is_some());
        for text in ["pedido 6", "resposta 6"] {
            let role = if text.starts_with("pedido") {
                Role::User
            } else {
                Role::Assistant
            };
            let id = store.append(&sid, &NewMessage::new(role, text)).unwrap();
            let msg = if role == Role::User {
                ChatMessage::user(text)
            } else {
                ChatMessage::assistant(text, Vec::new())
            };
            hist.push(msg, id);
        }
        let c = Cancel::default();
        let ready = pre.take(&hist, &c).expect("ready and still the front");
        let log = TurnLog::outside_turn(&store, &sid);
        let r = summarize_prepared(&store, &sid, &mut hist, ready, &c, &log, "prefire")
            .unwrap()
            .expect("stored");
        assert!(r.tokens_after < r.tokens_before);
        let wire = replay(&store.recent_messages(&sid, 100).unwrap());
        assert!(wire[0].content.starts_with(SUMMARY_HEADER), "{wire:?}");
        assert!(wire[0].content.contains("resumo escrito antes"));
        let rest: Vec<&str> = wire[1..].iter().map(|m| m.content.as_str()).collect();
        assert_eq!(rest[rest.len() - 2..], ["pedido 6", "resposta 6"]);
        assert!(rest[0].starts_with("pedido 5"), "{rest:?}");
        assert_eq!(hist.chat().len(), wire.len());
    }

    /// A summary for a front that changed meanwhile (a cut dropped turns), or
    /// one that failed, is not used: the cut writes its own.
    #[test]
    fn a_prefired_summary_for_another_history_is_dropped() {
        let c = Cancel::default();
        let (_store, _sid, mut hist) = exchanges(6);
        let mut pre = Prefire::default();
        pre.start(&hist, 0, |_, _| Ok("resumo".into())).unwrap();
        hist.items.remove(0);
        assert!(pre.take(&hist, &c).is_none());
        assert!(pre.idle());

        let (_store, _sid, hist) = exchanges(6);
        pre.start(&hist, 0, |_, _| Err("429".into())).unwrap();
        assert!(pre.take(&hist, &c).is_none());
    }

    /// One still being written is waited for (less than starting over), and
    /// the turn's cancel ends that wait, stopping the side thread too.
    #[test]
    fn a_prefired_summary_still_being_written_is_waited_for() {
        let (_store, _sid, hist) = exchanges(6);
        let mut pre = Prefire::default();
        pre.start(&hist, 0, |_, _| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            Ok("resumo lento".into())
        })
        .unwrap();
        let ready = pre.take(&hist, &Cancel::default()).expect("waited");
        assert_eq!(ready.text, "resumo lento");

        let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = stopped.clone();
        pre.start(&hist, 0, move |_, own| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !own.is_cancelled() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            seen.store(own.is_cancelled(), std::sync::atomic::Ordering::SeqCst);
            Err("cancelado".into())
        })
        .unwrap();
        let turn = Cancel::default();
        let t2 = turn.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            t2.cancel();
        });
        let started = std::time::Instant::now();
        assert!(pre.take(&hist, &turn).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            stopped.load(std::sync::atomic::Ordering::SeqCst),
            "side thread kept going"
        );
    }

    #[test]
    fn stale_summarize_into_aborts_cleanly_after_newer_message_or_superseded_rewind() {
        struct MutatingSummarizer<F: Fn()>(F);
        impl<F: Fn()> Summarizer for MutatingSummarizer<F> {
            fn summarize(&self, _t: &str, _: &Cancel) -> std::result::Result<String, String> {
                (self.0)();
                Ok("resumo obsoleto".into())
            }
        }

        let scratch =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::Builder::new().tempdir_in(&scratch).unwrap();
        let db = dir.path().join("compact-stale.db");

        // Case 1: Concurrent newer message appended mid-summarization.
        {
            let store = Store::open(&db).unwrap();
            let sid = store
                .create_session("c1", SessionSource::Native)
                .unwrap()
                .id;
            for i in 0..4 {
                store
                    .append(&sid, &NewMessage::new(Role::User, format!("u{i}")))
                    .unwrap();
                store
                    .append(&sid, &NewMessage::new(Role::Assistant, format!("a{i}")))
                    .unwrap();
            }
            let rows = store.recent_messages(&sid, 100).unwrap();
            let mut hist = History::new(Vec::new(), replay_items(&rows));
            let db2 = db.clone();
            let sid2 = sid.clone();
            let log = TurnLog::outside_turn(&store, &sid);
            let sum = MutatingSummarizer(move || {
                let s2 = Store::open(&db2).unwrap();
                s2.append(&sid2, &NewMessage::new(Role::User, "concurrent msg"))
                    .unwrap();
            });
            let res = summarize_into(
                &store,
                &sid,
                &mut hist,
                0,
                &sum,
                &Cancel::default(),
                &log,
                "auto",
            )
            .unwrap();
            assert!(res.is_none(), "stale snapshot must skip inserting summary");
            assert!(!store.has_open_compaction(&sid).unwrap());
            let all = store.messages(&sid, 100, 0).unwrap();
            assert!(all.iter().all(|m| !m.content.contains("resumo obsoleto")));
        }

        // Case 2: Concurrent rewind supersedes rows in lo..=hi mid-summarization.
        {
            let store = Store::open(&db).unwrap();
            let sid = store
                .create_session("c2", SessionSource::Native)
                .unwrap()
                .id;
            let mut ids = Vec::new();
            for i in 0..4 {
                ids.push(
                    store
                        .append(&sid, &NewMessage::new(Role::User, format!("u{i}")))
                        .unwrap(),
                );
                ids.push(
                    store
                        .append(&sid, &NewMessage::new(Role::Assistant, format!("a{i}")))
                        .unwrap(),
                );
            }
            let boundary = ids[2];
            let rows = store.recent_messages(&sid, 100).unwrap();
            let mut hist = History::new(Vec::new(), replay_items(&rows));
            let db2 = db.clone();
            let sid2 = sid.clone();
            let log = TurnLog::outside_turn(&store, &sid);
            let sum = MutatingSummarizer(move || {
                let s2 = Store::open(&db2).unwrap();
                s2.conn()
                    .execute(
                        "UPDATE messages SET superseded = 1 WHERE session_id = ?1 AND id > ?2",
                        (&sid2, boundary),
                    )
                    .unwrap();
            });
            let res = summarize_into(
                &store,
                &sid,
                &mut hist,
                0,
                &sum,
                &Cancel::default(),
                &log,
                "auto",
            )
            .unwrap();
            assert!(res.is_none(), "rewound rows must prevent summary insertion");
            assert!(!store.has_open_compaction(&sid).unwrap());
            let all = store.messages(&sid, 100, 0).unwrap();
            assert!(all.iter().all(|m| !m.content.contains("resumo obsoleto")));
        }
    }

    /// One refused account does not leave the history to grow: the next
    /// summarizer in the chain answers.
    #[test]
    fn a_refused_summarizer_falls_through_to_the_next() {
        struct Refuses;
        impl Summarizer for Refuses {
            fn summarize(&self, _: &str, _: &Cancel) -> std::result::Result<String, String> {
                Err("rate limited (429)".into())
            }
        }
        struct Answers;
        impl Summarizer for Answers {
            fn summarize(&self, _: &str, _: &Cancel) -> std::result::Result<String, String> {
                Ok("resumo".into())
            }
        }
        let chain: [&dyn Summarizer; 2] = [&Refuses, &Answers];
        let first_ok = chain
            .iter()
            .find_map(|s| s.summarize("t", &Cancel::default()).ok());
        assert_eq!(first_ok.as_deref(), Some("resumo"));
        // The compact model falls back to the subagent model, then the turn's.
        let mut st = zerith_core::Settings::default();
        assert_eq!(compact_model_spec(&st, "claude:x"), "claude:x");
        st.routing.subagent_model = Some("openrouter:cheap".into());
        assert_eq!(compact_model_spec(&st, "claude:x"), "openrouter:cheap");
        st.routing.compact_model = Some("openrouter:summ".into());
        assert_eq!(compact_model_spec(&st, "claude:x"), "openrouter:summ");
    }
}
