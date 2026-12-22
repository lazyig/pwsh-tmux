//! tmux's hyperlinks.c: one list holds the links of every screen, oldest first, and the
//! oldest goes when it reaches `MAX_HYPERLINKS`. A cell only refers to its link, so the
//! URI and id go with it and the cell has no link from then on.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::{Arc, Weak};

use crate::Hyperlink;

const MAX_HYPERLINKS: usize = 5000;

#[derive(Debug)]
struct Slot {
    set: u64,
    link: Arc<Hyperlink>,
}

/// A cell's link.
#[derive(Clone, Debug)]
pub struct LinkRef(Weak<Slot>);

impl LinkRef {
    /// hyperlinks_get: the link, unless the list has dropped it.
    #[must_use]
    pub fn get(&self) -> Option<Arc<Hyperlink>> {
        self.0.upgrade().map(|slot| Arc::clone(&slot.link))
    }
}

impl PartialEq for LinkRef {
    fn eq(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for LinkRef {}

struct Registry {
    /// The only strong references to the slots.
    all: VecDeque<Arc<Slot>>,
    /// Links with an id, by set, id and URI.
    named: BTreeMap<(u64, String, String), Weak<Slot>>,
}

impl Registry {
    const fn new() -> Self {
        Self { all: VecDeque::new(), named: BTreeMap::new() }
    }

    fn unname(named: &mut BTreeMap<(u64, String, String), Weak<Slot>>, slot: &Slot) {
        if !slot.link.id.is_empty() {
            named.remove(&(slot.set, slot.link.id.clone(), slot.link.uri.clone()));
        }
    }
}

#[cfg(not(test))]
fn registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    static REGISTRY: std::sync::Mutex<Registry> = std::sync::Mutex::new(Registry::new());
    f(&mut REGISTRY.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

// each test its own list, so that one filling it does not take another's links
#[cfg(test)]
fn registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    std::thread_local!(static REGISTRY: core::cell::RefCell<Registry> = const { core::cell::RefCell::new(Registry::new()) });
    REGISTRY.with(|r| f(&mut r.borrow_mut()))
}

/// One screen's links (struct hyperlinks), shared by its clones as hyperlinks_copy
/// shares them; they leave the list with the last.
pub(crate) struct LinkSet(u64);

// without the number, so that screens in the same state print the same
impl core::fmt::Debug for LinkSet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("LinkSet")
    }
}

impl LinkSet {
    pub(crate) fn new() -> Self {
        static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
        Self(NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed))
    }

    /// hyperlinks_put of a URI and id already vis-encoded: a link with an id is shared
    /// by id and URI, one without is always new.
    pub(crate) fn put(&self, id: String, uri: String) -> LinkRef {
        static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
        registry(|r| {
            let key = (!id.is_empty()).then(|| (self.0, id.clone(), uri.clone()));
            if let Some(slot) = key.as_ref().and_then(|k| r.named.get(k)) {
                return LinkRef(slot.clone());
            }
            let inner = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            let link = Arc::new(Hyperlink { inner, id, external_id: alloc::format!("tmux{inner:X}"), uri });
            let slot = Arc::new(Slot { set: self.0, link });
            let weak = Arc::downgrade(&slot);
            if let Some(key) = key {
                r.named.insert(key, weak.clone());
            }
            r.all.push_back(slot);
            if r.all.len() == MAX_HYPERLINKS {
                if let Some(old) = r.all.pop_front() {
                    Registry::unname(&mut r.named, &old);
                }
            }
            LinkRef(weak)
        })
    }

    /// hyperlinks_reset
    pub(crate) fn reset(&self) {
        registry(|r| {
            let named = &mut r.named;
            r.all.retain(|slot| {
                let keep = slot.set != self.0;
                if !keep {
                    Registry::unname(named, slot);
                }
                keep
            });
        });
    }
}

impl Drop for LinkSet {
    fn drop(&mut self) {
        self.reset();
    }
}
