//! A media player whose only decoders are the tracers.
//!
//! - [`media`] opens files and has one thin adapter for each decoder.
//! - [`player`] plays a file in time, on threads of its own.
//! - [`check`] decodes a file without playing it.
//! - [`compare`] sets the pictures of a tracer against those of FFmpeg.
//! - [`folder`] checks many files and sorts the gaps.
//! - [`gaps`] collects what the tracers cannot do.
//! - [`update`] gets newer versions of the tracers and the player.
//! - [`ui`] is the window.

pub mod check;
pub mod compare;
pub mod folder;
pub mod gaps;
pub mod media;
pub mod player;
pub mod ui;
pub mod update;
