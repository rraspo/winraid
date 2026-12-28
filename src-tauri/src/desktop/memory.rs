//! How much memory the web view may hold, decided from window visibility.

/// The memory target the web view is asked to honour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTarget {
    /// Full caches and the GPU working set: a window is on screen.
    Normal,
    /// Trim caches and release memory: the window is hidden in the tray.
    Low,
}

/// A visible window keeps its normal footprint; a hidden one is trimmed.
pub fn memory_target(window_visible: bool) -> MemoryTarget {
    if window_visible {
        MemoryTarget::Normal
    } else {
        MemoryTarget::Low
    }
}
