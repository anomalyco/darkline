//! `transition`: set or clear what a presentation needs per page — the effect played on
//! arrival (`/Trans`) and how long the page stays up (`/Dur`). Both are page attributes, so they
//! survive a later page reorder as the pages they are written on.

use crate::Global;
use crate::cmd::edit::{EditFiles, edit_each};
use crate::input::parse_pages;
use crate::out::Fail;
use clap::{Args, Subcommand};
use reader_core::{PageTransition, TransitionDimension, TransitionDirection, TransitionMotion, TransitionStyle};
use reader_ops::edit::{EditDoc, Op, SaveOptions};

#[derive(Subcommand, Debug)]
pub enum TransitionAction {
    /// Set how long pages stay up (`--seconds`) and/or the effect that plays into them.
    Set(TransitionSetArgs),
    /// Remove page timing: both `/Dur` and `/Trans`, or one of them.
    Clear(TransitionClearArgs),
}

#[derive(Args, Debug)]
pub struct TransitionArgs {
    #[command(subcommand)]
    pub action: TransitionAction,
}

#[derive(Args, Debug)]
pub struct TransitionSetArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Pages to change (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Seconds each page stays up before an automatic advance (`/Dur`; 0 advances at once).
    #[arg(long, allow_hyphen_values = true)]
    pub seconds: Option<f32>,
    /// The effect: split, blinds, box, wipe, dissolve, glitter, replace, fly, push, cover, uncover
    /// or fade.
    #[arg(long)]
    pub style: Option<String>,
    /// How long the effect runs, in seconds (default 1; 0.01 to 60).
    #[arg(long)]
    pub duration: Option<f32>,
    /// Split, blinds and box: `h` (horizontal bands) or `v` (vertical).
    #[arg(long)]
    pub dimension: Option<String>,
    /// Split, box and fly: `in` or `out`.
    #[arg(long)]
    pub motion: Option<String>,
    /// Wipe, glitter, fly, push, cover and uncover: `0`, `90`, `180`, `270`, `315` or `none`.
    #[arg(long)]
    pub direction: Option<String>,
    /// Fly: the start or end scale (default 1).
    #[arg(long)]
    pub scale: Option<f32>,
    /// Fly: paint an opaque patch behind the moving page.
    #[arg(long)]
    pub opaque: bool,
}

#[derive(Args, Debug)]
pub struct TransitionClearArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Pages to change (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Remove `/Dur` (the page's hold).
    #[arg(long)]
    pub seconds: bool,
    /// Remove `/Trans` (the arrival effect).
    #[arg(long)]
    pub transition: bool,
}

fn style_of(s: &str) -> Result<TransitionStyle, Fail> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "split" => TransitionStyle::Split,
        "blinds" => TransitionStyle::Blinds,
        "box" => TransitionStyle::Box,
        "wipe" => TransitionStyle::Wipe,
        "dissolve" => TransitionStyle::Dissolve,
        "glitter" => TransitionStyle::Glitter,
        "replace" | "r" | "none" => TransitionStyle::Replace,
        "fly" => TransitionStyle::Fly,
        "push" => TransitionStyle::Push,
        "cover" => TransitionStyle::Cover,
        "uncover" => TransitionStyle::Uncover,
        "fade" => TransitionStyle::Fade,
        _ => return Err(Fail::usage(format!("`{s}` isn't a transition style: split, blinds, box, wipe, dissolve, glitter, replace, fly, push, cover, uncover or fade"))),
    })
}

fn dimension_of(s: &str) -> Result<TransitionDimension, Fail> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "h" | "horizontal" => TransitionDimension::Horizontal,
        "v" | "vertical" => TransitionDimension::Vertical,
        _ => return Err(Fail::usage("`--dimension` is h or v")),
    })
}

fn motion_of(s: &str) -> Result<TransitionMotion, Fail> {
    Ok(match s.trim().to_ascii_lowercase().as_str() {
        "in" | "i" | "inward" => TransitionMotion::Inward,
        "out" | "o" | "outward" => TransitionMotion::Outward,
        _ => return Err(Fail::usage("`--motion` is in or out")),
    })
}

fn direction_of(s: &str) -> Result<TransitionDirection, Fail> {
    if s.trim().eq_ignore_ascii_case("none") {
        return Ok(TransitionDirection::None);
    }
    let deg = s.trim().parse::<f32>().map_err(|_| Fail::usage("`--direction` is 0, 90, 180, 270, 315 or none"))?;
    if ![0.0, 90.0, 180.0, 270.0, 315.0].contains(&deg) {
        return Err(Fail::usage("`--direction` is 0, 90, 180, 270, 315 or none"));
    }
    Ok(TransitionDirection::Degrees(deg as u16))
}

fn transition_of(a: &TransitionSetArgs) -> Result<Option<PageTransition>, Fail> {
    let tuned = a.duration.is_some() || a.dimension.is_some() || a.motion.is_some() || a.direction.is_some() || a.scale.is_some() || a.opaque;
    let Some(style) = a.style.as_deref() else {
        if tuned {
            return Err(Fail::usage("--duration, --dimension, --motion, --direction, --scale and --opaque go with --style"));
        }
        return Ok(None);
    };
    Ok(Some(PageTransition {
        style: style_of(style)?,
        duration: a.duration.unwrap_or(1.0),
        dimension: a.dimension.as_deref().map(dimension_of).transpose()?.unwrap_or_default(),
        motion: a.motion.as_deref().map(motion_of).transpose()?.unwrap_or_default(),
        direction: a.direction.as_deref().map(direction_of).transpose()?.unwrap_or_default(),
        scale: a.scale.unwrap_or(1.0),
        opaque: a.opaque,
    }))
}

pub fn transition(a: &TransitionArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        TransitionAction::Set(x) => set(x, g),
        TransitionAction::Clear(x) => clear(x, g),
    }
}

fn set(a: &TransitionSetArgs, g: &Global) -> Result<(), Fail> {
    let transition = transition_of(a)?;
    if transition.is_none() && a.seconds.is_none() {
        return Err(Fail::usage("say what to set: --seconds (how long a page stays up), --style (the effect), or both"));
    }
    edit_each("transition", &a.files, g, |_, doc: &mut EditDoc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        if let Some(t) = &transition {
            doc.apply(Op::SetPageTransition { pages: pages.clone(), transition: Some(*t) }).map_err(Fail::from)?;
        }
        if let Some(seconds) = a.seconds {
            doc.apply(Op::SetPageDuration { pages: pages.clone(), seconds: Some(seconds) }).map_err(Fail::from)?;
        }
        let shown: Vec<usize> = pages.iter().map(|p| p + 1).collect();
        Ok((SaveOptions::default(), serde_json::json!({"pages": shown, "seconds": a.seconds, "transition": transition}), vec![]))
    })
}

fn clear(a: &TransitionClearArgs, g: &Global) -> Result<(), Fail> {
    let (seconds, transition) = match (a.seconds, a.transition) {
        (false, false) => (true, true),
        (s, t) => (s, t),
    };
    edit_each("transition", &a.files, g, |_, doc: &mut EditDoc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        if transition {
            doc.apply(Op::SetPageTransition { pages: pages.clone(), transition: None }).map_err(Fail::from)?;
        }
        if seconds {
            doc.apply(Op::SetPageDuration { pages: pages.clone(), seconds: None }).map_err(Fail::from)?;
        }
        let shown: Vec<usize> = pages.iter().map(|p| p + 1).collect();
        Ok((SaveOptions::default(), serde_json::json!({"pages": shown, "seconds": seconds, "transition": transition}), vec![]))
    })
}
