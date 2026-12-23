//! Safe event and state types reported by the player.

use std::time::Duration;

/// The lifecycle state of an [`crate::AvPlayer`], mirroring the native
/// `OH_AVPlayer_State` values without exposing the sys type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayerState {
    Idle,
    Initialized,
    Prepared,
    Playing,
    Paused,
    Stopped,
    Completed,
    Released,
    Error,
    /// A state value reported by a newer OS version that this crate does
    /// not know about.
    Unknown(u32),
}

impl PlayerState {
    #[cfg_attr(not(target_env = "ohos"), allow(dead_code))]
    pub(crate) fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::Idle,
            1 => Self::Initialized,
            2 => Self::Prepared,
            3 => Self::Playing,
            4 => Self::Paused,
            5 => Self::Stopped,
            6 => Self::Completed,
            7 => Self::Released,
            8 => Self::Error,
            other => Self::Unknown(other),
        }
    }
}

/// Why the player transitioned to a new state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StateChangeReason {
    /// Triggered by a user operation (play/pause/seek/...).
    User,
    /// Triggered by the system (e.g. audio focus loss in background).
    Background,
    Unknown(i32),
}

impl StateChangeReason {
    #[cfg_attr(not(target_env = "ohos"), allow(dead_code))]
    pub(crate) fn from_raw(raw: i32) -> Self {
        match raw {
            0 => Self::User,
            1 => Self::Background,
            other => Self::Unknown(other),
        }
    }
}

/// The kind of a buffering notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BufferingType {
    /// Buffering started.
    Start,
    /// Buffering ended.
    End,
    /// Buffering progress, in percent (0..=100).
    Percent,
    /// Duration of cached data playable, in milliseconds.
    CachedDuration,
    Unknown(u32),
}

impl BufferingType {
    #[cfg_attr(not(target_env = "ohos"), allow(dead_code))]
    pub(crate) fn from_raw(raw: u32) -> Self {
        match raw {
            1 => Self::Start,
            2 => Self::End,
            3 => Self::Percent,
            4 => Self::CachedDuration,
            other => Self::Unknown(other),
        }
    }
}

/// Informational events emitted by the player, delivered through the
/// callback registered with [`crate::AvPlayer::set_info_callback`].
///
/// The crate parses the native `OH_AVFormat` payloads internally; consumers
/// only ever see these plain Rust values. Events are delivered on an
/// AVPlayer-internal thread, so callbacks must be `Send` and should not
/// block for long.
#[derive(Debug, Clone, PartialEq)]
pub enum InfoEvent {
    /// The player lifecycle state changed.
    StateChanged {
        state: PlayerState,
        reason: StateChangeReason,
    },
    /// The video resolution became known or changed.
    ResolutionChanged { width: i32, height: i32 },
    /// The media duration became known or changed.
    DurationUpdated { duration: Duration },
    /// Periodic playback position update.
    PositionUpdated { position: Duration },
    /// A seek operation completed at the given position.
    SeekDone { position: Duration },
    /// Buffering status update.
    BufferingUpdate { kind: BufferingType, value: i32 },
    /// Whether the media source was detected to be a live stream.
    LiveStreamDetected(bool),
    /// The playback volume changed.
    VolumeChanged(f32),
}
