//! Application model split into cohesive modules:
//! hosts, settings, connection form, dialogs, SFTP/transfer state and terminal/tab state.
//! `AppState` and its transitions live in [`app`]; all public types are re-exported here
//! so `zzzterm::model::*` remains the stable public path.

mod app;
mod dialogs;
mod form;
mod hosts;
mod settings;
mod sftp;
mod terminal;

pub use app::*;
pub use dialogs::*;
pub use form::*;
pub use hosts::*;
pub use settings::*;
pub use sftp::*;
pub use terminal::*;
