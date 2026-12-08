use std::cell::Cell;

use crate::Error;

thread_local! {
    static OUTPUT_LIMIT: Cell<usize> = const { Cell::new(usize::MAX) };
}

pub const LIMIT_MESSAGE: &str = "SKP exceeds export size limit";

pub fn limited<T>(limit: usize, write: impl FnOnce() -> T) -> T {
    struct Restore(usize);
    impl Drop for Restore {
        fn drop(&mut self) {
            OUTPUT_LIMIT.set(self.0);
        }
    }

    let _restore = Restore(OUTPUT_LIMIT.replace(limit));
    write()
}

pub(crate) fn limit() -> usize {
    OUTPUT_LIMIT.get()
}

pub(crate) fn check(length: usize) -> Result<(), Error> {
    if length > limit() {
        return Err(Error(LIMIT_MESSAGE.into()));
    }
    Ok(())
}
