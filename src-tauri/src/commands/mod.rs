//! Tauri commands — thin IPC shells over pure `processing/` logic.
//! One module per domain as the backend grows: hash.rs, image.rs, rename.rs,
//! pdf.rs, docs.rs.

pub mod audio;
pub mod docs;
pub mod hash;
pub mod image;
pub mod imageex;
pub mod pdf;
pub mod rename;
pub mod video;
