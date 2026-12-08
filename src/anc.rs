use maestro::service::settings::{AncState, AncrGestureLoop};

/// Picks the noise-control mode to switch to when the panel icon is
/// middle-clicked. Returns `None` to do nothing.
///
/// `current` is the buds' current mode and `enabled` is the user's
/// "touch-and-hold cycle" config from the buds (which modes the long-press
/// gesture rotates through). Either may be `None` if not read yet.
pub fn next_anc_mode(
    current: Option<AncState>,
    enabled: Option<AncrGestureLoop>,
) -> Option<AncState> {
    // TODO(human): choose the next mode
    let _ = (current, enabled);
    None
}
