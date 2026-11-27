//! Phase 2 W1c: one protected write operation (FOLLOWUPS 83c).
//!
//! **Tier A, for the reviewer.** [`write_once`] is the only caller of
//! [`Batch::build`] and [`Link::exchange_batch`] (both `pub(crate)`), so a
//! write is always, in one call with nothing in between: the gate check
//! (R2), the batch built from the gate's own approval and profile (83b), one
//! atomic send on a bounded pipe (83a; R2), the reply check, and on any
//! failure the write lock closed for the rest of the session with the
//! evidence returned (R3). A refusal sends nothing and changes nothing.
//!
//! The caller keeps the evidence ([`crate::cheat_finder::kept_log::keep_evidence`])
//! and must treat a [`WriteOutcome::Failed`] as the end of writing for the
//! session (the lock it passed is now closed, and the link may be broken).

use std::time::Duration;

use crate::cheat_finder::retroarch_stdin::link::{BATCH_TIMEOUT, Link};
use crate::cheat_finder::write::{
    ActiveEntry, Batch, BatchOk, Canary, CoreCheck, Evidence, Order, Refusal, SeriousFailure,
    SessionIdentity, SessionState, WriteGate, WriteLock, WriteRequest,
};

/// What the gate needs besides the lock (which [`write_once`] borrows and,
/// on a serious failure, closes).
#[derive(Clone, Copy)]
pub struct GateInputs<'a> {
    pub session: &'a str,
    pub state: SessionState,
    pub profile_id: &'a str,
    pub core: Option<&'a dyn CoreCheck>,
    pub byte_order: Option<Order>,
    pub active: &'a [ActiveEntry],
    pub pause_confirmed: bool,
}

#[derive(Debug)]
pub enum WriteOutcome {
    /// Nothing was sent: the gate, the batch rules or the link refused.
    Refused(Refusal),
    /// Sent, and every reply was exactly as expected.
    Written(BatchOk),
    /// Sent (or being sent), and something was not as expected. The write
    /// lock is closed; keep the evidence.
    Failed {
        failure: SeriousFailure,
        evidence: Box<Evidence>,
    },
}

/// One write, start to end. `timeout` is capped at [`BATCH_TIMEOUT`] (O1).
pub fn write_once(
    link: &mut Link,
    lock: &mut WriteLock,
    inputs: &GateInputs<'_>,
    request: &WriteRequest,
    identity: SessionIdentity,
    canary: Canary,
    timeout: Duration,
) -> WriteOutcome {
    if !link.writes_bounded() {
        return WriteOutcome::Refused(Refusal(
            "the command pipe could not be bounded, so this session writes nothing".into(),
        ));
    }
    if let Some(why) = link.broken() {
        return WriteOutcome::Refused(Refusal(format!(
            "the command channel is no longer trusted ({why}), so nothing is written"
        )));
    }
    let approved = {
        let gate = WriteGate {
            session: inputs.session,
            state: inputs.state,
            profile_id: inputs.profile_id,
            core: inputs.core,
            byte_order: inputs.byte_order,
            lock,
            active: inputs.active,
            pause_confirmed: inputs.pause_confirmed,
        };
        gate.check(request)
    };
    let approved = match approved {
        Ok(a) => a,
        Err(r) => return WriteOutcome::Refused(r),
    };
    let batch = match Batch::build(approved, identity, canary) {
        Ok(b) => b,
        Err(r) => return WriteOutcome::Refused(r),
    };
    let exchange = link.exchange_batch(batch, timeout.min(BATCH_TIMEOUT));
    let raw = exchange.raw.join("\n");
    let failure = match &exchange.replies {
        Ok(replies) => match exchange.sent.verify(replies) {
            Ok(ok) => return WriteOutcome::Written(ok),
            Err(f) => f,
        },
        Err(e) => SeriousFailure {
            reason: format!("the replies did not complete: {e}"),
        },
    };
    lock.close(&failure.reason);
    let evidence = Box::new(exchange.sent.evidence(&raw, &failure));
    WriteOutcome::Failed { failure, evidence }
}

#[cfg(test)]
mod tests;
