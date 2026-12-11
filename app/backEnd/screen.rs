//! See the game window and click on it, in Background or Idle mode.

use crate::types::PlayMode;

/// One captured frame of the game window's client area, RGBA8.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// `Ok(())` if Background mode works on this machine, else the reason to show in the GUI.
pub fn background_supported() -> Result<(), String> {
    Err("not implemented".into())
}

/// Handle to the running game window. Coordinates are relative to its client area.
pub struct Screen {
    pub mode: PlayMode,
}

impl Screen {
    /// Attach to the game window. `Err` if the window isn't open.
    pub fn attach(_mode: PlayMode) -> Result<Self, String> {
        Err("not implemented".into())
    }

    pub fn capture(&mut self) -> Result<Frame, String> {
        Err("not implemented".into())
    }

    pub fn click(&mut self, _x: u32, _y: u32) -> Result<(), String> {
        Err("not implemented".into())
    }

    /// Idle mode only: true while the user is using the mouse/keyboard.
    pub fn user_active(&self) -> bool {
        false
    }
}
