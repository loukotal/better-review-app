//! Images in Markdown (PR descriptions, comments, reviews). GitHub attachments go through the
//! review server's authenticated `/api/github-asset/<id>` proxy (they're private for private
//! repos); other `https` images are fetched directly. Everything is fetched once per launch and
//! decoded by Rune's image cache. The cache and entries live on the UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use rune::{Image, ImageCache, Waker};

/// The review server's base URL, set once the server is up.
pub static API_BASE: OnceLock<String> = OnceLock::new();

const MAX_BYTES: u64 = 25 * 1024 * 1024;

enum Slot {
    Loading,
    Ready(Image),
    Failed,
}

thread_local! {
    static CACHE: RefCell<Option<ImageCache>> = const { RefCell::new(None) };
    static IMAGES: RefCell<HashMap<String, Slot>> = RefCell::new(HashMap::new());
}

/// `AppSpec::setup`: the cache wakes the UI when a picture finishes decoding.
pub fn setup(_: &mut crate::state::State, waker: Waker) {
    CACHE.with_borrow_mut(|c| *c = Some(ImageCache::new(waker)));
}

/// The picture for a Markdown image source, starting its download the first time it's asked for.
pub fn get(src: &str) -> Option<Image> {
    IMAGES.with_borrow_mut(|m| match m.get(src) {
        Some(Slot::Ready(img)) => Some(img.clone()),
        Some(_) => None,
        None => {
            m.insert(src.to_owned(), Slot::Loading);
            fetch(src.to_owned());
            None
        }
    })
}

/// The GitHub attachment id in a `github.com/user-attachments/assets/<id>` URL.
fn asset_id(src: &str) -> Option<&str> {
    let rest = src.trim().strip_prefix("https://github.com/user-attachments/assets/")?;
    let id = rest.split(['/', '?', '#']).next()?;
    let ok = id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    ok.then_some(id)
}

/// Where to download `src` from, or None for sources the app doesn't load.
fn resolve(src: &str) -> Option<String> {
    if let Some(id) = asset_id(src) {
        return Some(format!("{}/api/github-asset/{id}", API_BASE.get()?));
    }
    src.starts_with("https://").then(|| src.to_owned())
}

fn fetch(src: String) {
    let Some(url) = resolve(&src) else {
        IMAGES.with_borrow_mut(|m| m.insert(src, Slot::Failed));
        return;
    };
    let _ = rune::task::spawn("image-fetch", move || {
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(60))).build().into();
        let bytes = agent
            .get(&url)
            .call()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|mut r| r.body_mut().with_config().limit(MAX_BYTES).read_to_vec().ok());
        if let Some(h) = crate::state::HANDLE.get() {
            h.update(move |s, _| {
                let slot = match bytes {
                    Some(b) => CACHE.with_borrow(|c| c.as_ref().map(|c| Slot::Ready(c.load(b)))).unwrap_or(Slot::Failed),
                    None => Slot::Failed,
                };
                IMAGES.with_borrow_mut(|m| m.insert(src, slot));
                s.images_version += 1;
            });
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn github_attachment_ids() {
        assert_eq!(
            super::asset_id("https://github.com/user-attachments/assets/0b8a0f1c-1d2e-4f50-8a9b-0c1d2e3f4a5b"),
            Some("0b8a0f1c-1d2e-4f50-8a9b-0c1d2e3f4a5b")
        );
        assert_eq!(super::asset_id("https://github.com/user-attachments/assets/../../etc"), None);
        assert_eq!(super::asset_id("https://example.com/a.png"), None);
    }
}
