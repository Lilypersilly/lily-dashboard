#![allow(dead_code, unused_imports)]

pub mod animated_chevron;
pub mod confirm_pulse;
pub mod fade_in_image;
pub mod gliding_indicator;
pub mod marquee_text;
pub mod pin_button;
pub mod smooth_bar;

pub use animated_chevron::{
    animated_chevron, clamp_angle_deg, AnimatedChevron, AnimatedChevronState, CHEVRON_COLLAPSED_DEG,
    CHEVRON_DURATION, CHEVRON_EXPANDED_DEG,
};
pub use confirm_pulse::{
    confirm_pulse, ConfirmPulse, ConfirmPulseState, CONFIRM_PULSE_DURATION,
};
pub use fade_in_image::{fade_in_image, FadeInImage, FadeInState, FADE_IN_DURATION};
pub use gliding_indicator::{
    gliding_hash, gliding_indicator, gliding_target, GlidingEdgeBar, GlidingIndicator,
    GlidingIndicatorState, GlidingPillStyle, GlidingTarget, GLIDING_DEFAULT_DURATION,
    GLIDING_LIST_SELECTION_DURATION, GLIDING_SEGMENTED_DURATION, GLIDING_SIDEBAR_DURATION,
    GLIDING_WORKSPACE_DURATION,
};
pub use marquee_text::{
    marquee_text, MarqueeState, MarqueeText, MARQUEE_END_PAUSE, MARQUEE_SPEED_PX_PER_SEC,
    MARQUEE_START_PAUSE,
};
pub use pin_button::{
    animated_pin_button, AnimatedPinButton, PinButtonState, PIN_PINNED_DEG, PIN_TOGGLE_DURATION,
    PIN_UNPINNED_DEG,
};
pub use smooth_bar::{
    smooth_bar, smooth_scrubber, SmoothBar, SmoothBarState, SmoothScrubber,
    SMOOTH_BAR_DECAY_RATE, SMOOTH_BAR_SNAP_EPSILON,
};
