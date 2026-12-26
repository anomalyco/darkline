//! Lifting one thing off a page to preview moving, resizing or editing it: the page without it
//! (`under`) and the thing drawn alone (`ink`, rendered with a transparent background).

use super::EditDoc;
use super::text::TextTarget;
use crate::util::invalid;
use reader_core::{Overlay, Result};

/// What a lift isolates.
#[derive(Clone, Debug, PartialEq)]
pub enum LiftTarget {
    Text(TextTarget),
    Image(usize),
    Added(String),
}

/// The two layers of a lifted page: the page without the target, and the target alone.
pub struct Lift {
    /// The page with the target removed.
    pub under: Overlay,
    /// The page with only the target drawn (render with transparent background and
    /// `annotations: false`).
    pub ink: Overlay,
}

/// Lift `what` off `page` of `d`, without changing `d`.
pub fn lift(d: &EditDoc, page: usize, what: &LiftTarget) -> Result<Lift> {
    let mut u = d.clone();
    let mut k = d.clone();
    match what {
        LiftTarget::Text(target) => {
            super::text::delete_for_lift(&mut u, page, target)?;
            super::text::isolate_for_lift(&mut k, page, target)?;
        }
        LiftTarget::Image(index) => {
            super::page_images::remove_for_lift(&mut u, page, *index)?;
            super::page_images::isolate_for_lift(&mut k, page, *index)?;
        }
        LiftTarget::Added(id) => {
            let images = super::page_images::list(d, page)?;
            let image = images
                .iter()
                .find(|img| img.added.as_deref() == Some(id.as_str()))
                .ok_or_else(|| invalid(format!("there's no added image `{id}` on page {}", page + 1)))?;
            super::page_images::remove_for_lift(&mut u, page, image.index)?;
            super::page_images::isolate_for_lift(&mut k, page, image.index)?;
        }
    }
    Ok(Lift { under: u.overlay()?, ink: k.overlay()? })
}
