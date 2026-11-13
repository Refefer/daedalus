//! A live program's store: named values it keeps on the memory card between runs, for what
//! doesn't fit its small state (fetched lists, long texts, a history). The state goes into every
//! run; a stored value is only read when the program asks for it.
//!
//! This is the bookkeeping, apart from where the values are kept: the keys, the limits, and what
//! a run changed ([`Shelf`], over a [`Kept`] the device or a test supplies).

use std::collections::BTreeMap;

use serde_json::Value;

/// Most bytes of one stored value, as JSON.
pub const MAX_VALUE: usize = 32 * 1024;
/// Most keys a program keeps.
pub const MAX_KEYS: usize = 64;
/// Most bytes a program keeps in all.
pub const MAX_TOTAL: usize = 512 * 1024;

/// A stored value's name: 1–40 of a-z, 0-9, `_` and `-` (it is a file's name on the card, where
/// capitals wouldn't tell two keys apart).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StoreKey(String);

impl StoreKey {
    pub fn parse(key: &str) -> Result<StoreKey, String> {
        let ok = (1..=40).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if ok { Ok(StoreKey(key.to_owned())) } else { Err(format!("a store key is 1–40 of a-z, 0-9, _ and - (not \"{}\")", key.chars().take(60).collect::<String>())) }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Where a program's values are kept before a run changes them: the card, or nowhere yet (a
/// draft, a test).
pub trait Kept {
    /// Every key kept, with its value's bytes.
    fn sizes(&self) -> BTreeMap<StoreKey, usize>;
    /// A key's value, as JSON text.
    fn read(&self, key: &StoreKey) -> Option<String>;
}

/// Nothing kept: a draft's first round, a test's start.
pub struct Nothing;

impl Kept for Nothing {
    fn sizes(&self) -> BTreeMap<StoreKey, usize> {
        BTreeMap::new()
    }
    fn read(&self, _: &StoreKey) -> Option<String> {
        None
    }
}

/// What runs changed and haven't written to where the values are kept: a key's new value, or
/// `None` for one removed.
pub type Changes = BTreeMap<StoreKey, Option<String>>;

/// A program's store as one run sees it: what is kept, under what the run (and for a draft, the
/// rounds before it) changed.
pub struct Shelf {
    kept: Box<dyn Kept>,
    /// Read when first needed: most runs never touch the store.
    sizes: Option<BTreeMap<StoreKey, usize>>,
    changes: Changes,
}

impl Shelf {
    /// `changes`: what earlier rounds of a draft changed.
    pub fn new(kept: impl Kept + 'static, changes: Changes) -> Shelf {
        Shelf { kept: Box::new(kept), sizes: None, changes }
    }

    /// A store with nothing in it.
    pub fn empty() -> Shelf {
        Shelf::new(Nothing, Changes::new())
    }

    /// Every key's bytes, as they stand in this run.
    fn sizes(&mut self) -> &mut BTreeMap<StoreKey, usize> {
        let (kept, changes) = (&self.kept, &self.changes);
        self.sizes.get_or_insert_with(|| {
            let mut sizes = kept.sizes();
            for (key, change) in changes {
                match change {
                    Some(value) => sizes.insert(key.clone(), value.len()),
                    None => sizes.remove(key),
                };
            }
            sizes
        })
    }

    pub fn get(&self, key: &StoreKey) -> Option<Value> {
        let text = match self.changes.get(key) {
            Some(change) => change.clone(),
            None => self.kept.read(key),
        };
        serde_json::from_str(&text?).ok()
    }

    /// Keeps `value` under `key`, within the limits.
    pub fn set(&mut self, key: StoreKey, value: &Value) -> Result<(), String> {
        if value.is_null() {
            return Err(format!("store.set(\"{}\", value) needs a value; store.remove(key) removes one", key.as_str()));
        }
        let text = value.to_string();
        if text.len() > MAX_VALUE {
            return Err(format!(
                "store.set(\"{}\"): the value is {} bytes, at most {MAX_VALUE}; split it over several keys or keep less of each item",
                key.as_str(),
                text.len()
            ));
        }
        let sizes = self.sizes();
        if !sizes.contains_key(&key) && sizes.len() >= MAX_KEYS {
            return Err(format!("store.set(\"{}\"): the store already has {MAX_KEYS} keys; store.remove() the ones no longer needed (store.keys() lists them)", key.as_str()));
        }
        let others: usize = sizes.iter().filter(|(k, _)| **k != key).map(|(_, bytes)| bytes).sum();
        if others + text.len() > MAX_TOTAL {
            return Err(format!(
                "store.set(\"{}\"): the store would hold {} bytes, at most {MAX_TOTAL}; store.remove() what is no longer needed (store.keys() lists the keys)",
                key.as_str(),
                others + text.len()
            ));
        }
        sizes.insert(key.clone(), text.len());
        self.changes.insert(key, Some(text));
        Ok(())
    }

    pub fn remove(&mut self, key: StoreKey) {
        self.sizes().remove(&key);
        self.changes.insert(key, None);
    }

    pub fn keys(&mut self) -> Vec<String> {
        self.sizes().keys().map(|k| k.as_str().to_owned()).collect()
    }

    /// (keys, bytes) kept as this run leaves it.
    pub fn usage(&mut self) -> (usize, usize) {
        let sizes = self.sizes();
        (sizes.len(), sizes.values().sum())
    }

    /// Whether the run used the store at all.
    pub fn touched(&self) -> bool {
        self.sizes.is_some()
    }

    /// What is to be written where the values are kept.
    pub fn into_changes(self) -> Changes {
        self.changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Card(BTreeMap<StoreKey, String>);
    impl Kept for Card {
        fn sizes(&self) -> BTreeMap<StoreKey, usize> {
            self.0.iter().map(|(k, v)| (k.clone(), v.len())).collect()
        }
        fn read(&self, key: &StoreKey) -> Option<String> {
            self.0.get(key).cloned()
        }
    }
    fn key(k: &str) -> StoreKey {
        StoreKey::parse(k).unwrap()
    }

    #[test]
    fn keys_are_file_names() {
        for ok in ["stories", "story-41", "a_b", "0"] {
            assert!(StoreKey::parse(ok).is_ok(), "{ok}");
        }
        for bad in ["", "Stories", "a/b", "a.b", "a b", &"x".repeat(41)] {
            assert!(StoreKey::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_run_reads_what_is_kept_under_what_it_changed() {
        let card = Card([(key("stories"), "[1,2]".to_owned()), (key("old"), "\"x\"".to_owned())].into());
        let mut shelf = Shelf::new(card, Changes::new());
        assert!(!shelf.touched());
        assert_eq!(shelf.get(&key("stories")), Some(json!([1, 2])));
        assert_eq!(shelf.get(&key("none")), None);
        shelf.set(key("stories"), &json!([3])).unwrap();
        shelf.set(key("new"), &json!({"a": 1})).unwrap();
        shelf.remove(key("old"));
        assert_eq!(shelf.get(&key("stories")), Some(json!([3])));
        assert_eq!(shelf.get(&key("old")), None);
        assert_eq!(shelf.keys(), ["new", "stories"]);
        assert_eq!(shelf.usage(), (2, 3 + 7));
        let changes = shelf.into_changes();
        assert_eq!(changes.get(&key("old")), Some(&None));
        // A draft's next round starts from those changes.
        let mut next = Shelf::new(Nothing, changes);
        assert_eq!(next.keys(), ["new", "stories"]);
        assert_eq!(next.get(&key("new")), Some(json!({"a": 1})));
    }

    #[test]
    fn the_limits_hold() {
        let mut shelf = Shelf::empty();
        assert!(shelf.set(key("a"), &Value::Null).unwrap_err().contains("store.remove"));
        assert!(shelf.set(key("a"), &json!("x".repeat(MAX_VALUE))).unwrap_err().contains("at most 32768"));
        let big = json!("x".repeat(MAX_VALUE - 2));
        for i in 0..MAX_TOTAL / MAX_VALUE {
            shelf.set(key(&format!("k{i}")), &big).unwrap();
        }
        assert!(shelf.set(key("more"), &json!(1)).unwrap_err().contains("at most 524288"));
        // Replacing a value counts the new one only.
        shelf.set(key("k0"), &big).unwrap();
        shelf.remove(key("k1"));
        shelf.set(key("more"), &json!(1)).unwrap();

        let mut shelf = Shelf::empty();
        for i in 0..MAX_KEYS {
            shelf.set(key(&format!("k{i}")), &json!(i)).unwrap();
        }
        assert!(shelf.set(key("one-more"), &json!(1)).unwrap_err().contains("64 keys"));
        shelf.set(key("k3"), &json!("again")).unwrap();
    }
}
