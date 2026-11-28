//! The storage seams' test backends. Every suite that goes through `SyncStore` or
//! `OfflineStore` runs on the in-memory stand-ins and again on the SQLite cache (an
//! in-memory database with the app's schema): the same assertions, so the cache is
//! held to the behaviour the network layer and the download manager were written
//! against. A test picks its store with [`sync_store`] / [`offline_store`]; listing
//! it in a [`cache_backed!`] block adds the SQLite run.

use std::cell::Cell;
use std::sync::Arc;

use crate::cache::CacheStore;
use crate::offline_store::{MemoryOfflineStore, OfflineStore};
use crate::sync_store::{MemoryStore, SyncStore};

thread_local! {
    static ON_CACHE: Cell<bool> = const { Cell::new(false) };
}

/// Runs `test` with the SQLite cache behind [`sync_store`] and [`offline_store`].
pub fn with_cache(test: fn()) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ON_CACHE.with(|c| c.set(false));
        }
    }
    ON_CACHE.with(|c| c.set(true));
    let _reset = Reset;
    test();
}

pub fn on_cache() -> bool {
    ON_CACHE.with(Cell::get)
}

fn cache() -> Arc<CacheStore> {
    Arc::new(CacheStore::open_in_memory().expect("in-memory cache"))
}

pub fn sync_store() -> Arc<dyn SyncStore> {
    if on_cache() {
        cache()
    } else {
        Arc::new(MemoryStore::new())
    }
}

pub fn offline_store() -> Arc<dyn OfflineStore> {
    if on_cache() {
        cache()
    } else {
        Arc::new(MemoryOfflineStore::new())
    }
}

/// `cache_backed!(a, b)` inside a `mod on_cache {}` next to the tests: each listed
/// test of the parent module runs again with the SQLite stores.
macro_rules! cache_backed {
    ($($name:ident),* $(,)?) => {
        $(
            #[test]
            fn $name() {
                $crate::test_stores::with_cache(super::$name)
            }
        )*
    };
}
pub(crate) use cache_backed;
