use std::cell::Cell;

use crate::Error;

pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

thread_local! {
    static REMAINING: Cell<Option<usize>> = const { Cell::new(None) };
}

/// Apply the Arkita texture budget to a single parser pass. A rejected
/// allocation also fails the pass when a best-effort reader catches the error.
pub fn limited<T>(read: impl FnOnce() -> T) -> Result<T, Error> {
    struct Restore(Option<usize>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REMAINING.set(self.0);
        }
    }

    let _restore = Restore(REMAINING.replace(Some(MAX_TOTAL_BYTES)));
    let result = read();
    if REMAINING.get() == Some(usize::MAX) {
        return Err(limit_error());
    }
    Ok(result)
}

fn limit_error() -> Error {
    Error("SketchUp images exceed the conversion budget".into())
}

pub(crate) fn charge(bytes: usize) -> Result<(), Error> {
    REMAINING.with(|budget| {
        if let Some(remaining) = budget.get() {
            if remaining == usize::MAX || bytes > MAX_IMAGE_BYTES || bytes > remaining {
                budget.set(Some(usize::MAX));
                return Err(limit_error());
            }
            budget.set(Some(remaining - bytes));
        }
        Ok(())
    })
}
