use crate::error::{AppError, Result};

pub const SIDE_DB: &str = "_whoopsql";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Read,
    Write,
    Undo,
    DeleteBackup,
}

#[derive(Debug, Clone)]
pub struct AccessContext {
    pub read_only: bool,
    pub target_db: Option<String>,
}

/// Refuses changes in read-only sessions and user writes to the side database.
pub fn authorize(ctx: &AccessContext, action: Action) -> Result<()> {
    if ctx.read_only && action != Action::Read {
        return Err(AppError::forbidden(
            "read_only",
            "Read-only sessions cannot modify data or history",
        ));
    }

    if let Some(db) = ctx.target_db.as_deref()
        && db.eq_ignore_ascii_case(SIDE_DB)
        && action == Action::Write
    {
        return Err(AppError::forbidden(
            "protected_database",
            "Direct writes to _whoopsql are not allowed",
        ));
    }

    Ok(())
}
