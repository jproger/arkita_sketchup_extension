use std::cell::Cell;

use crate::Error;

pub const MAX_IMAGE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

thread_local! {
    static REMAINING: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

/// Apply the Arkita texture budget to a single parser pass. A rejected
/// allocation also fails the pass when a best-effort reader catches the error.
pub fn limited<T>(read: impl FnOnce() -> T) -> Result<T, Error> {
    with_limits(MAX_IMAGE_BYTES, MAX_TOTAL_BYTES, read)
}

/// Apply caller-specific bounds to encoded image allocations during one pass.
pub fn with_limits<T>(image_limit: usize, total_limit: usize, read: impl FnOnce() -> T) -> Result<T, Error> {
    struct Restore(Option<(usize, usize)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            REMAINING.set(self.0);
        }
    }

    let _restore = Restore(REMAINING.replace(Some((image_limit, total_limit))));
    let result = read();
    if REMAINING.get().is_some_and(|(_, remaining)| remaining == usize::MAX) {
        return Err(limit_error());
    }
    Ok(result)
}

fn limit_error() -> Error {
    Error("SketchUp images exceed the conversion budget".into())
}

pub(crate) fn charge(bytes: usize) -> Result<(), Error> {
    REMAINING.with(|budget| {
        if let Some((limit, remaining)) = budget.get() {
            if remaining == usize::MAX || bytes > limit || bytes > remaining {
                budget.set(Some((limit, usize::MAX)));
                return Err(limit_error());
            }
            budget.set(Some((limit, remaining - bytes)));
        }
        Ok(())
    })
}
