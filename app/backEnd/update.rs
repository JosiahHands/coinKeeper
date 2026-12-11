//! In-app updates from GitHub Releases. Manual by default; auto when enabled in settings.

pub struct Release {
    pub version: String,
}

/// `Ok(Some(_))` when a newer release exists.
pub fn check() -> Result<Option<Release>, String> {
    Ok(None)
}

/// Download and replace the running binary; the app restarts afterwards.
pub fn install(_release: &Release) -> Result<(), String> {
    Err("not implemented".into())
}
