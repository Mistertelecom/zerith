use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The user's answer to an `ApprovalNeeded` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    AllowOnce,
    /// Allow this tool for as long as the host keeps the same `ApprovalGate`.
    AllowSession,
    /// `AllowSession`, and save the event's `always` rule for the project.
    /// Without an `always` rule it is just `AllowSession`.
    AllowProject,
    Deny,
}

/// The UI's half: answers an `ApprovalNeeded { id, .. }` from any thread.
#[derive(Clone)]
pub struct ApprovalSender(mpsc::Sender<(u64, Approval)>);

impl ApprovalSender {
    /// Returns false when the turn is no longer listening (it ended or was
    /// cancelled); the answer is then moot.
    pub fn answer(&self, id: u64, approval: Approval) -> bool {
        self.0.send((id, approval)).is_ok()
    }
}

/// The turn's half. Keep one per conversation: `AllowSession` grants live
/// here, so a new gate starts asking again. Clones share everything: a
/// subagent holds a clone of its parent's gate, so its prompts reach the same
/// person through the parent's events (see [`ApprovalGate::relay`]).
pub type SharedGrants = Arc<Mutex<HashSet<String>>>;

#[derive(Clone)]
pub struct ApprovalGate {
    rx: Arc<Mutex<mpsc::Receiver<(u64, Approval)>>>,
    granted: SharedGrants,
    /// Answers that arrived for another waiter (parallel children).
    early: Arc<Mutex<HashMap<u64, Approval>>>,
    /// `ApprovalNeeded` events of subagents, for the parent loop to emit.
    relayed: Arc<Mutex<Vec<RunEvent>>>,
    /// Serializes interactive approval prompts across concurrent subagents/waiters.
    prompt_busy: Arc<(Mutex<bool>, Condvar)>,
    /// Someone is blocked on a person, not on the provider: the subagent
    /// stall watchdog must not kill a child that is waiting for an answer.
    waiting: Arc<AtomicUsize>,
    /// Answered prompts, children's included, for the root turn to write as
    /// `approval/wait` events (a child cannot reach the root's log).
    waits: Arc<Mutex<Vec<Value>>>,
}

/// RAII guard for an interactive approval prompt slot acquired via [`ApprovalGate::acquire_prompt_slot`].
pub struct PromptGuard<'a> {
    busy: &'a (Mutex<bool>, Condvar),
}

/// RAII guard for a waiter blocked on the person (see [`ApprovalGate::begin_wait`]).
pub struct WaitGuard<'a>(&'a ApprovalGate);

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Drop for PromptGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut g) = self.busy.0.lock() {
            *g = false;
        }
        self.busy.1.notify_all();
    }
}

pub fn approval_channel() -> (ApprovalSender, ApprovalGate) {
    approval_channel_with_grants(Arc::default())
}

/// Like [`approval_channel`], sharing `AllowSession` grants across turns in a conversation.
pub fn approval_channel_with_grants(grants: SharedGrants) -> (ApprovalSender, ApprovalGate) {
    let (tx, rx) = mpsc::channel();
    (
        ApprovalSender(tx),
        ApprovalGate {
            rx: Arc::new(Mutex::new(rx)),
            granted: grants,
            early: Arc::default(),
            relayed: Arc::default(),
            prompt_busy: Arc::new((Mutex::new(false), Condvar::new())),
            waiting: Arc::default(),
            waits: Arc::default(),
        },
    )
}

/// Computes the session grant key for a tool call. Simple `shell` commands get
/// a prefix scope (`shell:prefix:<prog> <subcmd> *` or `shell:prefix:<prog> *`),
/// whereas chained/piped/redirected commands require an exact normalized match
/// so `AllowSession` never widens to arbitrary suffixes.
pub fn approval_grant_key(tool: &str, args: &Value) -> String {
    if tool == "web_fetch" {
        return if args
            .get("allow_private")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "web_fetch:private".to_string()
        } else {
            "web_fetch".to_string()
        };
    }
    if tool != "shell" && tool != "monitor" {
        return tool.to_string();
    }
    // `monitor` runs a shell command: the same grant covers both.
    let tool = "shell";
    let Some(raw) = args.get("command").and_then(Value::as_str) else {
        return tool.to_string();
    };
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    if tokens.is_empty() {
        return tool.to_string();
    }
    let normalized = tokens.join(" ");
    let unsafe_meta = raw
        .chars()
        .any(|c| matches!(c, ';' | '&' | '|' | '`' | '>' | '<' | '\n' | '\r'))
        || raw.contains("$(");
    if unsafe_meta {
        return format!("shell:exact:{normalized}");
    }
    let tok0 = tokens[0];
    // A shell, an interpreter or a package runner runs any code: approving
    // `python manage.py test` for the session must not grant `python *`
    // (then `python -c "..."` would run unasked). Those stay exact.
    let prog = tok0
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(tok0)
        .trim_end_matches(".exe")
        .to_ascii_lowercase();
    const RUNS_ANY_CODE: &[&str] = &[
        "bash",
        "sh",
        "zsh",
        "dash",
        "ksh",
        "fish",
        "cmd",
        "powershell",
        "pwsh",
        "python",
        "python3",
        "py",
        "pypy",
        "pypy3",
        "node",
        "nodejs",
        "deno",
        "bun",
        "perl",
        "ruby",
        "php",
        "lua",
        "julia",
        "rscript",
        "osascript",
        "env",
        "npx",
        "pnpx",
        "xargs",
        "eval",
        "exec",
        "source",
        "wsl",
        "runas",
    ];
    if RUNS_ANY_CODE.contains(&prog.as_str()) {
        // The program alone must not be granted (then `python -c "..."` runs
        // unasked), but the script or module it runs can be: approving
        // `python manage.py test` covers `python manage.py migrate`. Inline
        // code (`-c`, `-e`, `-Command`, `/c`) stays exact.
        let script = tokens.get(1).filter(|t| {
            let low = t.to_ascii_lowercase();
            !matches!(
                low.as_str(),
                "-c" | "-e" | "-p" | "-r" | "-command" | "-encodedcommand" | "-enc" | "/c" | "/k"
            ) && !low.starts_with("-c")
                && !low.starts_with("-e")
        });
        return match script {
            // `python -m pytest`: the module is the script.
            Some(&"-m") => match tokens.get(2) {
                Some(module) => format!("shell:prefix:{tok0} -m {module} *"),
                None => format!("shell:exact:{normalized}"),
            },
            Some(s) if !s.starts_with('-') => format!("shell:prefix:{tok0} {s} *"),
            _ => format!("shell:exact:{normalized}"),
        };
    }
    if let Some(tok1) = tokens.get(1) {
        let plain_subcmd = !tok1.starts_with('-')
            && !tok1.contains(['/', '\\', '.', '='])
            && tok1
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if plain_subcmd {
            return format!("shell:prefix:{tok0} {tok1} *");
        }
    }
    format!("shell:prefix:{tok0} *")
}

const MAX_EARLY_ANSWERS: usize = 128;

fn park_early(map: &mut HashMap<u64, Approval>, id: u64, approval: Approval) {
    if !map.contains_key(&id) && map.len() >= MAX_EARLY_ANSWERS {
        if let Some(oldest) = map.keys().min().copied() {
            map.remove(&oldest);
        }
    }
    map.insert(id, approval);
}

impl ApprovalGate {
    /// Blocks until the answer for `id` arrives. Fails closed: a cancel, or a
    /// sender that went away, is a Deny. Several waiters may share the gate:
    /// an answer meant for another one is parked for it, not dropped.
    pub(crate) fn wait(&self, id: u64, cancel: &Cancel) -> Approval {
        loop {
            if cancel.is_cancelled() {
                return Approval::Deny;
            }
            if let Some(a) = self.early.lock().ok().and_then(|mut e| e.remove(&id)) {
                return a;
            }
            let Ok(rx) = self.rx.lock() else {
                return Approval::Deny;
            };
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok((got, a)) if got == id => return a,
                Ok((got, a)) => {
                    drop(rx);
                    if let Ok(mut e) = self.early.lock() {
                        park_early(&mut e, got, a);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Approval::Deny,
            }
        }
    }

    /// A subagent's prompt: queued here, emitted by the parent loop while it
    /// waits for the `agent` call (the child cannot reach the parent's
    /// `on_event`).
    pub(crate) fn relay(&self, e: RunEvent) {
        if let Ok(mut q) = self.relayed.lock() {
            q.push(e);
        }
    }

    pub(crate) fn take_relayed(&self) -> Vec<RunEvent> {
        self.relayed
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    /// Registers a waiter blocked on the person until the guard drops. The
    /// subagent stall watchdog reads this to tell "nobody answered yet" from
    /// "the provider went silent".
    pub(crate) fn begin_wait(&self) -> WaitGuard<'_> {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        WaitGuard(self)
    }

    /// Notes one answered prompt: how long the person took and what they
    /// chose. `asked_ms` is the Unix time the prompt went out.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn note_wait(
        &self,
        id: u64,
        tool: &str,
        asked_ms: i64,
        waited: Duration,
        answer: &str,
        subagent: bool,
        (call, reason): (&str, &str),
    ) {
        if let Ok(mut w) = self.waits.lock() {
            w.push(json!({
                "id": id,
                "tool": tool,
                "asked_ms": asked_ms,
                "waited_ms": waited.as_millis() as u64,
                "answer": answer,
                "subagent": subagent,
                "call": call,
                "reason": reason,
            }));
        }
    }

    /// The prompts answered since the last call (see [`Self::note_wait`]).
    pub(crate) fn take_waits(&self) -> Vec<Value> {
        self.waits
            .lock()
            .map(|mut w| std::mem::take(&mut *w))
            .unwrap_or_default()
    }

    /// Whether any turn or subagent sharing this gate is waiting on a person.
    pub(crate) fn waiting_on_person(&self) -> bool {
        self.waiting.load(Ordering::Relaxed) > 0
    }

    // ponytail: grants are per tool name ("allow shell for the session"), not
    // per command prefix. Key on (tool, pattern) if users want finer grants.
    pub(crate) fn granted(&self, tool: &str) -> bool {
        self.granted
            .lock()
            .map(|g| g.contains(tool))
            .unwrap_or(false)
    }

    pub(crate) fn grant(&self, tool: &str) {
        if let Ok(mut g) = self.granted.lock() {
            g.insert(tool.to_string());
        }
    }

    /// Acquires the exclusive interactive-prompt slot, polling `cancel` while waiting.
    /// Returns `None` immediately if `cancel` is triggered before the slot is free.
    pub fn acquire_prompt_slot(&self, cancel: &Cancel) -> Option<PromptGuard<'_>> {
        self.acquire_prompt_slot_pumping(cancel, &mut || {})
    }

    /// Like [`Self::acquire_prompt_slot`], calling `pump` on every wait tick.
    /// The root turn pumps relayed child prompts here: a background child may
    /// hold the slot while its own `ApprovalNeeded` waits in `relayed`.
    pub(crate) fn acquire_prompt_slot_pumping(
        &self,
        cancel: &Cancel,
        pump: &mut dyn FnMut(),
    ) -> Option<PromptGuard<'_>> {
        let (lock, cv) = &*self.prompt_busy;
        let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if cancel.is_cancelled() {
                return None;
            }
            if !*busy {
                *busy = true;
                return Some(PromptGuard {
                    busy: &self.prompt_busy,
                });
            }
            let (next, _) = cv
                .wait_timeout(busy, Duration::from_millis(50))
                .unwrap_or_else(|e| e.into_inner());
            drop(next);
            pump();
            busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// The UI's half of the steering channel: say something to the agent while
/// it works.
#[derive(Clone)]
pub struct InboxSender(mpsc::Sender<String>);

impl InboxSender {
    /// Returns false when the receiver is gone.
    pub fn send(&self, text: impl Into<String>) -> bool {
        self.0.send(text.into()).is_ok()
    }
}

/// The turn's half. Messages sent while a turn runs are drained at the next
/// step boundary (before the next model request, or before the turn would
/// end) and appended as user messages, stored and logged like any other.
/// The third slot holds what was already relayed to a running subagent: the
/// turn still reads it, but it no longer counts as pending.
pub struct InboxReceiver(
    Mutex<Option<mpsc::Receiver<String>>>,
    Mutex<Vec<String>>,
    Mutex<Vec<String>>,
);

impl InboxReceiver {
    /// What arrived so far. `close` also drops the receiver, so a later
    /// [`InboxSender::send`] returns false (the UI keeps the draft) instead
    /// of being acked into a turn that will never read it.
    pub(super) fn drain(&self, close: bool) -> Vec<String> {
        let Ok(mut slot) = self.0.lock() else {
            return Vec::new();
        };
        // What was relayed, then what `has_pending` pulled out: in order.
        let mut msgs: Vec<String> = self
            .2
            .lock()
            .map(|mut b| std::mem::take(&mut *b))
            .unwrap_or_default();
        msgs.extend(
            self.1
                .lock()
                .map(|mut b| std::mem::take(&mut *b))
                .unwrap_or_default(),
        );
        msgs.extend(
            slot.as_ref()
                .map(|rx| {
                    rx.try_iter()
                        .filter(|s| !s.trim().is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
        );
        if close {
            *slot = None;
        }
        msgs
    }

    /// What the person sent that the turn never read, once the turn is
    /// over (stopped, failed): the host gives it back to them. A stop
    /// dropped the receiver with the message in it, and the text typed to
    /// answer the agent was gone from the box and from the chat.
    pub fn take_unread(&self) -> Vec<String> {
        self.drain(true)
    }
}

impl InboxReceiver {
    /// Whether the person said something the turn has not read yet. What it
    /// pulls out is kept for the next drain, so a `sleep` can wake on a
    /// message without losing it.
    pub(crate) fn has_pending(&self) -> bool {
        let fresh: Vec<String> = self
            .0
            .lock()
            .ok()
            .and_then(|slot| {
                slot.as_ref()
                    .map(|rx| rx.try_iter().filter(|s| !s.trim().is_empty()).collect())
            })
            .unwrap_or_default();
        let Ok(mut buf) = self.1.lock() else {
            return false;
        };
        buf.extend(fresh);
        !buf.is_empty()
    }

    /// Hands what the person wrote to `deliver` (the subagents running while
    /// the turn waits on them). `Some(notes)`: delivered; the notes reach the
    /// turn at its next step instead, and are not handed over twice.
    pub(crate) fn relay(&self, deliver: impl FnOnce(&[String]) -> Option<Vec<String>>) {
        if !self.has_pending() {
            return;
        }
        let Ok(mut buf) = self.1.lock() else { return };
        if let Some(notes) = deliver(&buf) {
            buf.clear();
            if let Ok(mut r) = self.2.lock() {
                r.extend(notes);
            }
        }
    }
}

pub fn inbox_channel() -> (InboxSender, InboxReceiver) {
    let (tx, rx) = mpsc::channel();
    (
        InboxSender(tx),
        InboxReceiver(Mutex::new(Some(rx)), Mutex::default(), Mutex::default()),
    )
}

#[cfg(test)]
mod approval_tests {
    use super::*;

    #[test]
    fn park_early_caps_stale_answers_evicting_oldest_ids() {
        let mut map = HashMap::new();
        for id in 1..=(MAX_EARLY_ANSWERS as u64 + 10) {
            park_early(&mut map, id, Approval::AllowOnce);
        }
        assert_eq!(map.len(), MAX_EARLY_ANSWERS);
        assert!(!map.contains_key(&1));
        assert!(!map.contains_key(&10));
        assert!(map.contains_key(&11));
        assert!(map.contains_key(&(MAX_EARLY_ANSWERS as u64 + 10)));
    }
}
