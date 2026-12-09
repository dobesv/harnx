//! `LiveEventState`'s sequence fence: what a `Cancel` drops, and what a fork
//! keeps of it.
use super::*;
use harnx_core::event::TurnEvent;

#[test]
fn frontend_drops_live_events_below_cancel_seq() {
    let state = LiveEventState::default();
    let env = |after_seq| AdvisoryEnvelope::new(after_seq, AgentEvent::Turn(TurnEvent::Started));
    assert!(state.should_render(&env(41), 40));
    state.accept_interrupt(42);
    assert!(!state.should_render(&env(41), 40));
    // The fence drops what the `Cancel` overtook, not the interruption's own
    // output: an advisory stamped at the `Cancel` still renders.
    assert!(state.should_render(&env(42), 40));
    assert!(state.should_render(&env(43), 40));
}

#[test]
fn fork_keeps_the_cancel_fence_but_is_a_new_attachment() {
    let state = LiveEventState::default();
    state.accept_interrupt(10);
    let forked = state.fork();
    assert!(!forked.same_attachment(&state));
    assert!(!forked.should_render(
        &AdvisoryEnvelope::new(9, AgentEvent::Turn(TurnEvent::Started)),
        0
    ));
}

fn started(after_seq: u64) -> AdvisoryEnvelope {
    AdvisoryEnvelope::new(after_seq, AgentEvent::Turn(TurnEvent::Started))
}

#[test]
fn terminal_fence_drops_output_at_and_after_the_first_terminal_row() {
    let state = LiveEventState::default();
    assert!(state.should_render(&started(50), 0), "no terminal yet");
    state.accept_terminal(10);
    // Output stamped before the terminal still belongs to the watched turn.
    assert!(state.should_render(&started(9), 0));
    // A queued prompt can start exactly at the terminal row; it is not ours.
    assert!(!state.should_render(&started(10), 0));
    assert!(!state.should_render(&started(11), 0));
    assert!(!state.should_render_after(10, 5));
}

#[test]
fn terminal_fence_keeps_the_first_row_and_ignores_zero() {
    let state = LiveEventState::default();
    state.accept_terminal(0);
    assert!(
        state.should_render(&started(1_000), 0),
        "zero is no terminal"
    );
    state.accept_terminal(10);
    // Later observations cannot move the fence in either direction.
    state.accept_terminal(20);
    assert!(!state.should_render(&started(15), 0));
    state.accept_terminal(5);
    assert!(state.should_render(&started(9), 0));
    assert!(!state.should_render(&started(10), 0));
}

#[test]
fn terminal_fence_is_shared_by_clones_and_reset_by_fork() {
    let state = LiveEventState::default();
    let clone = state.clone();
    clone.accept_terminal(10);
    assert!(!state.should_render(&started(10), 0));
    // A re-attachment follows a new turn and starts without a terminal fence.
    let forked = state.fork();
    assert!(forked.should_render(&started(10), 0));
    forked.accept_terminal(30);
    assert!(forked.should_render(&started(29), 0));
    assert!(!forked.should_render(&started(30), 0));
    // The fork's own fence never reaches back into the original attachment.
    assert!(!state.should_render(&started(10), 0));
    assert!(!state.should_render(&started(29), 0));
}

#[test]
fn terminal_fence_combines_with_delivery_cancel_and_retirement_fences() {
    let state = LiveEventState::default();
    state.accept_terminal(10);
    state.accept_interrupt(6);
    // Window is [max(delivered, cancel), terminal).
    assert!(!state.should_render_after(5, 0), "below the cancel fence");
    assert!(state.should_render_after(6, 6));
    assert!(state.should_render_after(9, 6));
    assert!(!state.should_render_after(9, 12), "below delivered output");
    assert!(!state.should_render_after(10, 6));
    state.retire();
    assert!(!state.should_render_after(7, 6), "retired renders nothing");
}
