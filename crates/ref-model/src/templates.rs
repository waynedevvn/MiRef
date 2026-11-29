//! Data-only templates, with absolute canvas coordinates and page-relative panel rects.
use serde::{Deserialize, Serialize};
use crate::{Board, Item, ItemKind};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PanelTpl { pub title: String, pub hint: String, pub rect: [f64; 4] }
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageTpl { pub title: String, pub panels: Vec<PanelTpl> }
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Template { pub name: String, pub game: String, pub pages: Vec<PageTpl> }

fn page(title: &str, panels: &[(&str, &str)]) -> PageTpl {
    let n = panels.len();
    let row_counts: Vec<usize> = match n {
        0 => vec![],
        1..=3 => vec![n],
        4 => vec![2, 2],
        5 => vec![3, 2],
        6 => vec![3, 3],
        7 => vec![4, 3],
        8 => vec![4, 4],
        _ => {
            let mut r = vec![4; n / 4];
            let rem = n % 4;
            if rem == 1 {
                *r.last_mut().unwrap() = 3;
                r.push(2);
            } else if rem > 0 {
                r.push(rem);
            }
            r
        }
    };
    let rows = row_counts.len().max(1);
    let height = (1900. - (rows - 1) as f64 * 40.) / rows as f64;
    let mut out = Vec::with_capacity(n);
    let mut idx = 0;
    for (r, &cols) in row_counts.iter().enumerate() {
        let width = (3680. - (cols - 1) as f64 * 40.) / cols as f64;
        let y = 180. + r as f64 * (height + 40.);
        for c in 0..cols {
            let (ptitle, phint) = panels[idx];
            let x = 80. + c as f64 * (width + 40.);
            out.push(PanelTpl {
                title: ptitle.into(),
                hint: phint.into(),
                rect: [x, y, width, height],
            });
            idx += 1;
        }
    }
    PageTpl { title: title.into(), panels: out }
}

fn overview_page() -> PageTpl {
    let p = |title: &str, hint: &str, rect: [f64; 4]| PanelTpl {
        title: title.into(),
        hint: hint.into(),
        rect,
    };
    PageTpl {
        title: "00 Overview".into(),
        panels: vec![
            p("Pitch line", "Describe the game in one sentence.", [80., 170., 3680., 170.]),
            p("Logo direction", "Shape, lettering and logo references.", [80., 370., 590., 500.]),
            p("Color palette", "Add swatches with hex values.", [698., 370., 590., 500.]),
            p("Value & contrast", "Show the light and dark value hierarchy.", [1316., 370., 590., 500.]),
            p("Accent colors", "Highlight colors and where they appear.", [1934., 370., 590., 500.]),
            p("Symbol subjects", "Objects and motifs for the symbol set.", [2552., 370., 590., 500.]),
            p("Symbol rendering", "Materials, lighting and symbol finish.", [3170., 370., 590., 500.]),
            p("Theme & style", "Describe the visual theme and style.", [80., 900., 640., 1180.]),
            p("Main moodboard", "The central visual direction.", [748., 900., 1180., 800.]),
            p("Mood keywords", "Add chips describing the mood.", [748., 1728., 1180., 352.]),
            p("Render style", "Rendering and lighting references.", [1956., 900., 680., 480.]),
            p("VFX style", "Effects, energy and motion references.", [2664., 900., 448., 480.]),
            p("Key reference", "The strongest reference for this direction.", [1956., 1408., 1156., 672.]),
            p("Technical notes", "Production constraints and delivery notes.", [3140., 900., 620., 1180.]),
        ],
    }
}

pub fn builtin() -> Vec<Template> {
    vec![
        Template { name: "Hyper Casual".into(), game: "Hyper Casual".into(), pages: vec![
            page("00 Overview", &[("Core loop", "One sentence describing the repeatable player action."), ("Moodboard", "Visual direction, palette and reference images.")]),
            page("01 Gameplay", &[("Mechanic", "Input, response and fail state."), ("Difficulty", "Pacing, progression and tuning notes."), ("UI flow", "Start, play, pause and result states.")]),
            page("02 Art & Motion", &[("Characters", "Silhouette, expression and animation references."), ("Environment", "World, camera and composition."), ("Effects", "Feedback, particles and transitions.")]),
        ] },
        Template { name: "Web".into(), game: "Web".into(), pages: vec![
            page("00 Product", &[("Positioning", "Audience, promise and primary action."), ("Content map", "Pages, states and navigation.")]),
            page("01 Visual system", &[("Layout", "Grid, spacing and responsive behavior."), ("Type", "Type scale, hierarchy and content density."), ("Colour", "Palette, contrast and interaction states.")]),
            page("02 Screens", &[("Key screen", "Primary screen and user journey."), ("Components", "Reusable UI patterns and states."), ("Motion", "Transitions, feedback and loading.")]),
        ] },
    ]
}

pub fn apply(board: &mut Board, t: &Template) {
    let mut z = board.items().iter().map(|i|i.z).fold(0., f64::max) + 1.;
    for (index, page) in t.pages.iter().enumerate() {
        let x = index as f64 * 4240.;
        let mut frame = Item::new(ItemKind::Page { title: page.title.clone(), w: 3840., h: 2160. });
        frame.tf.x = x; frame.z = z; z += 1.;
        board.upsert(&frame);
        let mut header = Item::new(ItemKind::Text {
            text: format!("{}\nProject, audience, version, date",page.title), size: 42., color: [240,240,240,255], bold: true,
            background: None,
            box_size: None,
            fmt: Default::default(),
        });
        header.tf.x = x + 80.; header.tf.y = 40.; header.parent = Some(frame.id.clone()); header.z = z; z += 1.;
        board.upsert(&header);
        for panel in &page.panels {
            let [px,py,w,h] = panel.rect;
            let mut item = Item::new(ItemKind::Panel { title: panel.title.clone(), hint: panel.hint.clone(), w, h });
            item.tf.x = x + px; item.tf.y = py; item.parent = Some(frame.id.clone()); item.z = z; z += 1.;
            board.upsert(&item);
        }
    }
    board.commit();
}

pub fn from_board(board: &Board, name: &str) -> Template {
    let items = board.items();
    let pages = items.iter().filter_map(|page| {
        let ItemKind::Page { title, .. } = &page.kind else { return None; };
        let panels = items.iter().filter_map(|panel| {
            if panel.parent.as_deref() != Some(&page.id) { return None; }
            let ItemKind::Panel { title,hint,w,h } = &panel.kind else { return None; };
            Some(PanelTpl { title: title.clone(), hint: hint.clone(), rect: [panel.tf.x-page.tf.x,panel.tf.y-page.tf.y,*w,*h] })
        }).collect();
        Some(PageTpl { title: title.clone(), panels })
    }).collect();
    Template { name: name.into(), game: String::new(), pages }
}
pub fn to_json(t: &Template) -> String { serde_json::to_string_pretty(t).expect("template serialization") }
pub fn from_json(s: &str) -> anyhow::Result<Template> {
    let t: Template = serde_json::from_str(s)?;
    for page in &t.pages { for panel in &page.panels {
        let [x,y,w,h] = panel.rect;
        anyhow::ensure!(panel.rect.iter().all(|v|v.is_finite()) && x>=0. && y>=0. && w>0. && h>0. && x+w<=3840. && y+h<=2160., "panel rect outside page");
    } }
    Ok(t)
}
