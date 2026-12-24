//! Version history dialog (`30-versions`): graph, diff inspector, named saves, and restore.
use crate::i18n::{tr, tr_key, tr_str, trf};
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, Tone, Value, Widget};
use crate::versions::{self, VersionDiff, VersionKind, VersionMeta};
use crate::{Core, Effect};

fn short_hash(id: &str) -> String {
    let hex = blake3::hash(id.as_bytes()).to_hex();
    hex.as_str()[..7].to_owned()
}

fn translate_restored_target(target: &str) -> String {
    match target {
        "Automatic save" | "Automatic checkpoint" => tr("Automatic checkpoint").into_owned(),
        "First version" | "First saved version" => tr("First saved version").into_owned(),
        other => other.to_owned(),
    }
}

fn display_label(meta: &VersionMeta) -> String {
    match meta.kind {
        VersionKind::Auto if matches!(meta.label.as_str(), "Automatic save" | "Automatic checkpoint") => {
            tr("Automatic checkpoint").into_owned()
        }
        VersionKind::First if matches!(meta.label.as_str(), "First version" | "First saved version") => {
            tr("First saved version").into_owned()
        }
        VersionKind::Safety => {
            if let Some(rest) = meta
                .label
                .strip_prefix("Before restoring ")
                .or_else(|| meta.label.strip_prefix("Saved before restoring "))
            {
                let target = translate_restored_target(rest);
                trf("Saved before restoring {label}", &[("label", &target)])
            } else {
                meta.label.clone()
            }
        }
        VersionKind::Guard => {
            if let Some(rest) = meta.label.strip_prefix("Before ") {
                if let Some((author, count_part)) = rest.rsplit_once(" removed ")
                    && let Some(n) = count_part.split_whitespace().next().and_then(|s| s.parse::<usize>().ok())
                {
                    let items = count_items(n);
                    return trf("Before {author} removed {items}", &[("author", author), ("items", &items)]);
                }
                if let Some((author, count_part)) = rest.rsplit_once(" changed ")
                    && let Some(n) = count_part.split_whitespace().next().and_then(|s| s.parse::<usize>().ok())
                {
                    let items = count_items(n);
                    return trf("Before {author} changed {items}", &[("author", author), ("items", &items)]);
                }
            }
            meta.label.clone()
        }
        _ => meta.label.clone(),
    }
}

fn kind_tag(kind: VersionKind) -> Option<(&'static str, BadgeTone, Option<&'static str>)> {
    match kind {
        VersionKind::Manual => Some((tr_key("Named"), BadgeTone::Neutral, Some("tool-chip.svg"))),
        VersionKind::Guard => Some((tr_key("Protected"), BadgeTone::Warn, Some("shield-alert.svg"))),
        VersionKind::Safety => Some((tr_key("Before restore"), BadgeTone::Neutral, None)),
        VersionKind::First => Some((tr_key("Start"), BadgeTone::Neutral, None)),
        VersionKind::Auto => None,
    }
}

fn author_summary(meta: &VersionMeta) -> String {
    let you = tr("You");
    let who = meta.author.as_deref().unwrap_or(you.as_ref());
    match meta.also_by.len() {
        0 => who.to_owned(),
        1 => trf("{who} and 1 other", &[("who", who)]),
        n => {
            let count = n.to_string();
            trf("{who} and {count} others", &[("who", who), ("count", &count)])
        }
    }
}

fn count_items(count: usize) -> String {
    if count == 1 {
        tr("1 item").into_owned()
    } else {
        let n = count.to_string();
        trf("{count} items", &[("count", &n)])
    }
}

fn count_images(count: usize) -> String {
    if count == 1 {
        tr("1 image").into_owned()
    } else {
        let n = count.to_string();
        trf("{count} images", &[("count", &n)])
    }
}

fn count_newer(count: usize) -> String {
    if count == 1 {
        tr("1 newer item").into_owned()
    } else {
        let n = count.to_string();
        trf("{count} newer items", &[("count", &n)])
    }
}

fn month_day(days_since_epoch: i64) -> String {
    const MONTHS: [&str; 12] = [
        tr_key("Jan"), tr_key("Feb"), tr_key("Mar"), tr_key("Apr"), tr_key("May"), tr_key("Jun"),
        tr_key("Jul"), tr_key("Aug"), tr_key("Sep"), tr_key("Oct"), tr_key("Nov"), tr_key("Dec"),
    ];
    let days = days_since_epoch + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = (mp + if mp < 10 { 3 } else { -9 }) as usize;
    let label = tr_str(MONTHS.get(month.saturating_sub(1)).copied().unwrap_or("Jan"));
    let day_s = day.to_string();
    trf("{month} {day}", &[("month", label.as_ref()), ("day", &day_s)])
}

fn version_time(created: u64, now: u64, offset: i64) -> String {
    const DAY_MS: u64 = 86_400_000;
    let local = |t: u64| (t as i64 + offset).max(0) as u64;
    let (created, now) = (local(created), local(now));
    let hour = (created / 3_600_000) % 24;
    let minute = (created / 60_000) % 60;
    let time = format!("{hour:02}:{minute:02}");
    let created_day = created / DAY_MS;
    let now_day = now / DAY_MS;
    if created_day >= now_day {
        trf("Today, {time}", &[("time", &time)])
    } else if now_day - created_day == 1 {
        trf("Yesterday, {time}", &[("time", &time)])
    } else {
        let md = month_day(created_day as i64);
        format!("{md}, {time}")
    }
}

fn restore_note(diff: VersionDiff) -> String {
    let mut parts = Vec::new();
    if diff.added > 0 {
        let items = count_items(diff.added);
        parts.push(trf("brings back {items}", &[("items", &items)]));
    }
    if diff.changed > 0 {
        let items = count_items(diff.changed);
        parts.push(trf("changes {items}", &[("items", &items)]));
    }
    if diff.removed > 0 {
        let items = count_newer(diff.removed);
        parts.push(trf("removes {items}", &[("items", &items)]));
    }
    let lead = match parts.as_slice() {
        [] => tr("This version matches the current board.").into_owned(),
        [a] => trf("Restoring {a}.", &[("a", a)]),
        [a, b] => trf("Restoring {a} and {b}.", &[("a", a), ("b", b)]),
        [a, b, c] => trf("Restoring {a}, {b}, and {c}.", &[("a", a), ("b", b), ("c", c)]),
        _ => unreachable!(),
    };
    trf(
        "{lead} Everyone sharing the board gets the result. The current board is kept as a version.",
        &[("lead", &lead)],
    )
}

fn collect_lanes(list: &[VersionMeta]) -> Vec<String> {
    let mut lanes = vec!["You".to_owned()];
    for meta in list {
        if let Some(author) = &meta.author
            && !author.trim().is_empty()
            && !lanes.iter().any(|name| name == author)
        {
            lanes.push(author.clone());
        }
    }
    lanes
}

fn dl_row(id: &str, key: &str, value: String) -> Node {
    Node::with(
        format!("versions:dl:{id}"),
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                format!("versions:dl:{id}:key"),
                Widget::Text { text: key.into(), tone: Tone::Muted },
            ),
            Node::leaf(
                format!("versions:dl:{id}:val"),
                Widget::Text { text: value, tone: Tone::Normal },
            ),
        ],
    )
}

fn diff_box(id: &str, value: String, label: &str, tone: BadgeTone) -> Node {
    Node::with(
        format!("versions:diff:{id}"),
        Widget::Stack { gap: theme::SPACE_2 },
        vec![
            Node::leaf(
                format!("versions:diff:{id}:num"),
                Widget::Badge { label: value, tone, icon: None, dot: false },
            ),
            Node::leaf(
                format!("versions:diff:{id}:lbl"),
                Widget::Text { text: label.into(), tone: Tone::Muted },
            ),
        ],
    )
}

fn inspector(core: &Core, meta: &VersionMeta, now: u64, read_only: bool) -> Node {
    let mut head_children = vec![Node::leaf(
        "versions:aside:hash",
        Widget::Badge {
            label: short_hash(&meta.id),
            tone: BadgeTone::Neutral,
            icon: Some("version-commit.svg".into()),
            dot: false,
        },
    )];
    if let Some((label, tone, _)) = kind_tag(meta.kind) {
        head_children.push(Node::leaf(
            "versions:aside:tag",
            Widget::Badge { label: tr_str(label).into_owned(), tone, icon: None, dot: false },
        ));
    }
    let mut dl_rows = vec![dl_row(
        "by",
        &tr("By"),
        meta.author.as_deref().map_or_else(|| tr("You").into_owned(), |name| core.board_id.as_deref()
            .and_then(|board| crate::access::person_by_name(core, board, name)).unwrap_or_else(|| name.into())),
    )];
    if !meta.also_by.is_empty() {
        let also: Vec<String> = meta
            .also_by
            .iter()
            .map(|name| if name == "You" { tr("You").into_owned() } else { name.clone() })
            .collect();
        dl_rows.push(dl_row("also", &tr("Also"), also.join(", ")));
    }
    dl_rows.push(dl_row("when", &tr("When"), version_time(meta.created, now, core.device.utc_offset_ms())));
    dl_rows.push(dl_row(
        "board",
        &tr("Board"),
        format!("{}, {}", count_items(meta.items), count_images(meta.images)),
    ));

    let mut aside_children = vec![
        Node::with("versions:aside:meta", Widget::Row { gap: theme::SPACE_6 }, head_children),
        Node::leaf(
            "versions:aside:title",
            Widget::Text { text: display_label(meta), tone: Tone::Normal },
        ),
        Node::with("versions:aside:dl", Widget::Stack { gap: theme::SPACE_6 }, dl_rows),
        Node::leaf(
            "versions:aside:diff-head",
            Widget::Text { text: tr("Compared with the current board").into_owned(), tone: Tone::Muted },
        ),
    ];

    match versions::preview(core, &meta.id) {
        Ok(diff) => {
            aside_children.push(Node::with(
                "versions:diff",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    diff_box("added", format!("+{}", diff.added), &tr("brought back"), BadgeTone::Live),
                    diff_box("changed", format!("~{}", diff.changed), &tr("changed"), BadgeTone::Neutral),
                    diff_box("removed", format!("−{}", diff.removed), &tr("removed"), BadgeTone::Danger),
                ],
            ));
            aside_children.push(Node::leaf(
                "versions:aside:note",
                Widget::Text { text: restore_note(diff), tone: Tone::Muted },
            ));
        }
        Err(error) => {
            aside_children.push(Node::leaf(
                "versions:diff",
                Widget::Text { text: error.to_string(), tone: Tone::Error },
            ));
        }
    }

    aside_children.push(Node::leaf(
        "versions:restore",
        Widget::ActionButton {
            label: tr("Restore this version").into_owned(),
            icon: Some("reset.svg".into()),
            shortcut: None,
            kind: ButtonKind::Gold,
            disabled: read_only,
        },
    ));

    Node::with("versions:aside", Widget::Stack { gap: theme::SPACE_12 }, aside_children)
}

/// Build the Version history dialog (`30-versions`) using Studio's graph metadata.
pub fn build(core: &Core) -> Option<Node> {
    cut!();
    if core.dialog != Some(Panel::Versions) {
        return None;
    }
    let list = versions::list(core);
    let selected = core.versions.selected.as_str();
    let read_only = crate::sync::read_only(core);
    let now = core.device.now_ms();
    let lanes = collect_lanes(&list);
    let current_items = core.board.as_ref().map_or(0, |b| b.items().len());
    let items_text = count_items(current_items);
    let current_subtitle = trf("{items} in the latest version", &[("items", &items_text)]);

    let graph_entries: Vec<_> = list
        .iter()
        .enumerate()
        .map(|(idx, meta)| {
            let lane = match meta.author.as_deref() {
                None => 0,
                Some(name) => lanes.iter().position(|n| n == name).unwrap_or(0),
            };
            let (delta, delta_kind) = match list.get(idx + 1) {
                Some(prev) => {
                    let d = meta.items as isize - prev.items as isize;
                    if d > 0 {
                        (format!("+{d}"), "plus")
                    } else if d < 0 {
                        (format!("−{}", -d), "minus")
                    } else {
                        ("0".into(), "neutral")
                    }
                }
                None => (meta.items.to_string(), "neutral"),
            };
            let tag = kind_tag(meta.kind);
            serde_json::json!({
                "id": meta.id,
                "shortHash": short_hash(&meta.id),
                "created": meta.created,
                "kind": meta.kind,
                "label": display_label(meta),
                "tag": tag.map(|(lbl, _, _)| tr_str(lbl).into_owned()),
                "tagIcon": tag.and_then(|(_, _, ico)| ico),
                "author": meta.author,
                "alsoBy": meta.also_by,
                "items": meta.items,
                "images": meta.images,
                "restoredFrom": meta.restored_from,
                "who": author_summary(meta),
                "when": version_time(meta.created, now, core.device.utc_offset_ms()),
                "delta": delta,
                "deltaKind": delta_kind,
                "lane": lane,
            })
        })
        .collect();

    let display_lane = |idx: usize, name: &String| -> String {
        if idx == 0 && name == "You" { tr("You").into_owned() } else { name.clone() }
    };
    let lane_json: Vec<_> = lanes
        .iter()
        .enumerate()
        .map(|(idx, name)| {
            serde_json::json!({
                "name": display_lane(idx, name),
                "peerIndex": idx % theme::PEER_COLORS.len(),
            })
        })
        .collect();

    let toolbar = Node::with(
        "versions:toolbar",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::with(
                "versions:save-form",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf(
                        "versions:name",
                        Widget::Field {
                            label: String::new(),
                            value: core.versions.name.clone(),
                            placeholder: tr("Name the board as it is now").into_owned(),
                            max_len: 80,
                            error: String::new(),
                            disabled: read_only || core.board.is_none(),
                        },
                    ),
                    Node::leaf(
                        "versions:save",
                        Widget::ActionButton {
                            label: tr("Save version").into_owned(),
                            icon: Some("tool-chip.svg".into()),
                            shortcut: None,
                            kind: ButtonKind::Surface,
                            disabled: read_only
                                || core.board.is_none()
                                || core.versions.name.trim().is_empty(),
                        },
                    ),
                ],
            ),
            Node::with(
                "versions:legend",
                Widget::Row { gap: theme::SPACE_8 },
                lanes
                    .iter()
                    .enumerate()
                    .map(|(idx, name)| {
                        Node::leaf(
                            format!("versions:lane:{idx}"),
                            Widget::Badge {
                                label: display_lane(idx, name),
                                tone: BadgeTone::Neutral,
                                icon: None,
                                dot: true,
                            },
                        )
                    })
                    .collect(),
            ),
        ],
    );

    let current_label = tr("Current board").into_owned();
    let now_label = tr("Now").into_owned();
    let current_row = Node::with(
        "versions:current",
        Widget::Row { gap: theme::SPACE_8 },
        vec![
            Node::leaf(
                "versions:current:label",
                Widget::Text { text: current_label.clone(), tone: Tone::Normal },
            ),
            Node::leaf(
                "versions:current:tag",
                Widget::Badge { label: now_label.clone(), tone: BadgeTone::Live, icon: None, dot: false },
            ),
            Node::leaf(
                "versions:current:meta",
                Widget::Text { text: current_subtitle.clone(), tone: Tone::Muted },
            ),
        ],
    );

    let graph_node = Node::leaf(
        "versions:graph",
        Widget::Custom {
            kind: "version-graph".into(),
            data: serde_json::json!({
                "selected": (!selected.is_empty()).then_some(selected),
                "current": {
                    "label": current_label,
                    "tag": now_label,
                    "subtitle": current_subtitle,
                    "items": current_items,
                },
                "lanes": lane_json,
                "versions": graph_entries,
            })
            .to_string(),
        },
    );

    let aside = if let Some(meta) = list.iter().find(|m| m.id == selected) {
        inspector(core, meta, now, read_only)
    } else {
        Node::with(
            "versions:aside",
            Widget::Stack { gap: theme::SPACE_12 },
            vec![
                Node::leaf(
                    "versions:aside:empty",
                    Widget::Text {
                        text: tr("Select a version to inspect changes and restore.").into_owned(),
                        tone: Tone::Muted,
                    },
                ),
                Node::leaf(
                    "versions:restore",
                    Widget::ActionButton {
                        label: tr("Restore this version").into_owned(),
                        icon: Some("reset.svg".into()),
                        shortcut: None,
                        kind: ButtonKind::Gold,
                        disabled: true,
                    },
                ),
            ],
        )
    };

    Some(Node::with(
        "versions",
        Widget::Dialog { title: tr("Version history").into_owned() },
        vec![
            Node::leaf(
                "versions:subtitle",
                Widget::Text {
                    text: tr("Saved on this computer. People you share with cannot change these versions.")
                        .into_owned(),
                    tone: Tone::Muted,
                },
            ),
            toolbar,
            Node::leaf("versions:toolbar:divider", Widget::Divider),
            current_row,
            graph_node,
            Node::leaf("versions:aside:divider", Widget::Divider),
            aside,
        ],
    ))
}

/// Apply graph selections, draft names, saves, and restores.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    cut!();
    match (id, value) {
        ("versions", Value::Click) => {
            core.dialog = None;
            vec![Effect::View]
        }
        ("versions:graph", Value::Text(id)) => {
            if versions::list(core).iter().any(|meta| meta.id == id) {
                core.versions.selected = id;
            }
            vec![Effect::View]
        }
        ("versions:name", Value::Text(name)) => {
            core.versions.name = name.chars().take(80).collect();
            vec![Effect::View]
        }
        ("versions:save", Value::Click) => {
            let mut effects = versions::save_manual(core, &core.versions.name.clone());
            effects.push(Effect::View);
            effects
        }
        ("versions:restore", Value::Click) => {
            versions::restore(core, &core.versions.selected.clone())
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{
        self,
        tests::{populate, setup, successful},
    };
    use ref_editor::Command;

    #[test]
    fn versions_dialog_matches_demo_structure_and_actions() {
        let (mut core, _, _) = setup();
        successful(library::create(&mut core, "9682 Art direction", ""));
        populate(&mut core, 3);
        successful(versions::save_manual(&mut core, "Pre-review lighting pass"));
        core.board
            .as_mut()
            .unwrap()
            .commit(Command::Delete { ids: vec!["n0".into()] })
            .unwrap();
        successful(versions::show(&mut core));

        let tree = build(&core).unwrap();
        assert!(matches!(&tree.widget, Widget::Dialog { title } if title == "Version history"));
        assert!(tree.find("versions:subtitle").is_some());
        assert!(tree.find("versions:name").is_some());
        assert!(tree.find("versions:save").is_some());
        assert!(tree.find("versions:graph").is_some());
        assert!(tree.find("versions:diff").is_some());
        assert!(tree.find("versions:restore").is_some());

        assert_eq!(
            restore_note(VersionDiff { added: 12, changed: 4, removed: 2 }),
            "Restoring brings back 12 items, changes 4 items, and removes 2 newer items. \
             Everyone sharing the board gets the result. The current board is kept as a version."
        );

        handle(&mut core, "versions:name", Value::Text("Before colour pass v2".into()));
        let saved = handle(&mut core, "versions:save", Value::Click);
        assert!(saved.contains(&Effect::View));
        assert!(versions::list(&core).iter().any(|m| m.label == "Before colour pass v2"));

        handle(&mut core, "versions", Value::Click);
        assert!(core.dialog.is_none());
    }
}
