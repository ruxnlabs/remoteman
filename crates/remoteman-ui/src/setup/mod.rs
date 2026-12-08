//! The installers' pages (crates/remoteman-host-installer-windows: the host's and the viewer's), as
//! Guesthouse's installer draws them. Each installer keeps its own steps, words and buttons'
//! actions; what is here only draws.

mod chrome;
mod list;
mod pages;
mod parts;
mod steps;

pub use chrome::{page, titlebar, titlebar_with};
pub use list::{State, badge, button, card, check_box, plain_row, row};
pub use pages::{failure, progress};
pub use parts::{NoticeKind, caption, heading, notice_banner};
pub use steps::{Row, steps_card};
