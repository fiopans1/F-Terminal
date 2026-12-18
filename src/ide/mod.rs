//! Modular subsystems powering Agent IDE: session persistence, `.editorconfig`,
//! specialized file viewers, Git gutter hunks, external formatters, live file
//! watching, and optional stdio LSP integration.

pub mod editorconfig;
pub mod formatter;
pub mod git_gutter;
pub mod image_decode;
pub mod lsp;
pub mod render_extra;
pub mod session;
pub mod symbols_extra;
pub mod viewers;
pub mod watcher;
