//! The web view is trimmed while the main window is hidden in the tray and
//! restored when it is shown again.

use winraid_lib::desktop::memory::{memory_target, MemoryTarget};

#[test]
fn a_hidden_window_gets_the_low_target() {
    assert_eq!(memory_target(false), MemoryTarget::Low);
}

#[test]
fn a_visible_window_gets_the_normal_target() {
    assert_eq!(memory_target(true), MemoryTarget::Normal);
}
