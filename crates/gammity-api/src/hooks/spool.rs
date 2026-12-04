//! The on-disk spool of a notify hook: `<data_dir>/hooks/<endpoint id>/` (JSON Lines segments
//! and the acknowledged position), bounded by size and age (AD-H20 of the hooks plan).
//!
//! Filled in by the notify engine task. A `data_dir` that is not writable degrades the hook
//! (it queues in memory only, shown in its status); it never stops a stream.
