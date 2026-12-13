//! `dockPhase.ts`: the Lead dock grows open, fades its content out, then shrinks back.

use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DockPhase {
    #[default]
    Closed,
    Growing,
    Open,
    Fading,
    Shrinking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockEvent {
    Expand,
    Minimize,
    /// The phase's motion finished.
    Settled,
    /// The saved state says open, with no motion: a project shown again.
    Restored,
    /// The saved state says closed, or the Lead lost its session.
    Dropped,
}

/// `--duration-gentle`, the panel's slide.
const GENTLE: Duration = Duration::from_millis(280);
/// `--duration-quick`, the content's fade.
pub const QUICK: Duration = Duration::from_millis(140);
/// The shrink takes `SHRINK_SHARE` of the grow.
const SHRINK: Duration = Duration::from_millis(196);

impl DockPhase {
    pub fn next(self, event: DockEvent) -> Self {
        use DockEvent as E;
        use DockPhase as P;
        match (event, self) {
            (E::Expand, P::Closed) => P::Growing,
            (E::Minimize, P::Open | P::Growing) => P::Fading,
            (E::Settled, P::Growing) => P::Open,
            (E::Settled, P::Fading) => P::Shrinking,
            (E::Settled, P::Shrinking) => P::Closed,
            (E::Restored, P::Closed) => P::Open,
            (E::Dropped, P::Open) => P::Closed,
            (_, phase) => phase,
        }
    }

    /// How long the phase's motion runs before it settles; `None` for a resting phase.
    pub fn motion(self) -> Option<Duration> {
        match self {
            Self::Growing => Some(GENTLE),
            Self::Fading => Some(QUICK),
            Self::Shrinking => Some(SHRINK),
            Self::Open | Self::Closed => None,
        }
    }

    /// Where the phase's motion ends: a motion the board stops showing jumps there.
    pub fn rest(self) -> Self {
        match self {
            Self::Growing | Self::Open => Self::Open,
            Self::Fading | Self::Shrinking | Self::Closed => Self::Closed,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Growing => "growing",
            Self::Open => "open",
            Self::Fading => "fading",
            Self::Shrinking => "shrinking",
        }
    }
}
