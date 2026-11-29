//! LAN session controls, peer identities, blob transfer progress and relay settings (`35-lan.html`).
use crate::access;
use crate::i18n::{tr, trf};
use crate::panels::share::{link, muted, text};
use crate::panels::toasts;
use crate::theme;
use crate::ui::{BadgeTone, ButtonKind, Node, Panel, Value, Widget};
use crate::{sync, Core, Effect};

fn action_btn(id: &str, label: &str, icon: Option<&str>, kind: ButtonKind, disabled: bool) -> Node {
    Node::leaf(id, Widget::ActionButton {
        label: label.into(), icon: icon.map(str::to_owned), shortcut: None, kind, disabled,
    })
}

fn short_node(node: &str) -> String {
    if node.chars().count() > 14 {
        let prefix: String = node.chars().take(14).collect();
        format!("{prefix}…")
    } else {
        node.to_owned()
    }
}

fn first_name(name: &str, email: &str) -> String {
    let trimmed = name.trim();
    if !trimmed.is_empty() {
        trimmed.split_whitespace().next().unwrap_or(trimmed).to_owned()
    } else {
        email.split('@').next().unwrap_or(email).to_owned()
    }
}

/// `.band-head`: a band's title on the left and its quiet note on the right.
fn band_head(id: &str, title: &str, aside: String) -> Node {
    Node::with(format!("{id}:head"), Widget::Row { gap: theme::SPACE_12 },
        vec![muted(&format!("{id}:title"), title), muted(&format!("{id}:aside"), aside)])
}

fn format_mib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

/// Build the LAN dialog only while it is open.
pub fn build(core: &Core) -> Option<Node> {
    if core.dialog != Some(Panel::Lan) {
        return None;
    }
    let id = core.board_id.as_deref();
    let session = id.and_then(|board| core.sync.sessions.get(board));
    let board_err = id
        .and_then(|board| sync::board_error(core, board))
        .or_else(|| (id.is_none() && !core.sync.last_error.is_empty()).then_some(core.sync.last_error.as_str()));
    let mut children = Vec::new();

    if let Some(board) = id {
        children.push(muted("lan:subtitle", access::board_title(core, board)));
    }

    // Master toggle + active local session bar
    // `.toggle-row`: the switch with its title and help beside it.
    let mut session_band = vec![Node::with("lan:toggle", Widget::Stack { gap: theme::SPACE_2 }, vec![
        Node::leaf("lan:enabled", Widget::Toggle {
            label: tr("Local network sync").into_owned(),
            value: session.is_some(),
            disabled: id.is_none(),
        }),
        muted(
            "lan:enabled-help",
            tr("Sync edits and full-resolution media directly over studio Wi-Fi or Ethernet."),
        ),
    ])];

    if board_err.is_some() {
        let bar = vec![
            Node::leaf(
                "lan:state",
                Widget::Badge { label: tr("Connection error").into_owned(), tone: BadgeTone::Danger, icon: None, dot: true },
            ),
            action_btn("lan:retry-connect", &tr("Retry"), Some("retry.svg"), ButtonKind::Surface, id.is_none()),
        ];
        session_band.push(Node::with("lan:session-bar", Widget::Row { gap: theme::SPACE_10 }, bar));
    } else if let Some(sess) = session {
        let count = sess.peers.len();
        let count_s = count.to_string();
        let via_relay = sync::uses_relay(core, id);
        let status = match (via_relay, count) {
            (true, 1) => tr("Sharing is on. 1 teammate connected via relay.").into_owned(),
            (true, _) => trf("Sharing is on. {count} teammates connected via relay.", &[("count", &count_s)]),
            (false, 1) => tr("Sharing is on. 1 teammate connected on LAN.").into_owned(),
            (false, _) => trf("Sharing is on. {count} teammates connected on LAN.", &[("count", &count_s)]),
        };
        let mut bar = vec![Node::leaf(
            "lan:state",
            Widget::Badge { label: status, tone: BadgeTone::Live, icon: None, dot: true },
        )];
        if link(core).is_some() {
            bar.push(action_btn("lan:copy-link", &tr("Copy link"), Some("duplicate.svg"), ButtonKind::Gold, false));
        }
        session_band.push(Node::with("lan:session-bar", Widget::Row { gap: theme::SPACE_10 }, bar));
    } else if core.auth.busy {
        session_band.push(muted("lan:state", tr("Signing in with Google…")));
    } else if !core.auth.error.is_empty() {
        let mut row = vec![Node::leaf(
            "lan:state",
            Widget::Text { text: core.auth.error.clone(), tone: crate::ui::Tone::Error },
        )];
        if core.auth.configured != Some(false) {
            row.push(action_btn("lan:retry", &tr("Retry"), Some("retry.svg"), ButtonKind::Surface, false));
        }
        session_band.push(Node::with("lan:auth-error", Widget::Row { gap: theme::SPACE_10 }, row));
    } else {
        session_band.push(muted("lan:state", tr("LAN sync is off")));
    }

    if let Some(board) = id && let Some(waiting) = access::waiting_text(core, board) {
        session_band.push(muted("lan:waiting", waiting));
    }
    children.push(Node::with("lan:session-band", Widget::Stack { gap: theme::SPACE_10 }, session_band));

    if let Some(sess) = session {
        // Connected teammates
        let online_s = sess.peers.len().to_string();
        let mut peer_rows = vec![band_head("lan:peers", &tr("Connected teammates"), trf("{count} online", &[("count", &online_s)]))];
        if sess.peers.is_empty() {
            peer_rows.push(muted("lan:peers:empty", tr("No teammates connected yet.")));
            if core.sync.firewall_blocked {
                peer_rows.push(muted(
                    "lan:firewall-hint",
                    tr("Windows Firewall may be blocking local sync. Allow MiRef on Private networks in Windows Defender Firewall so teammates on your LAN can find this device."),
                ));
            }
        }
        for (idx, (node, user)) in sess.peers.iter().enumerate() {
            let prefix = format!("lan:peer:{node}");
            let name = access::display_name(&user.name, &user.email);
            let selected = sess.presence.get(node).map_or(0, |p| p.selection.len());
            let activity = if selected > 0 {
                let s = selected.to_string();
                trf("{count} selected", &[("count", &s)])
            } else {
                tr("Viewing").into_owned()
            };
            peer_rows.push(Node::with(
                &prefix,
                Widget::Row { gap: theme::SPACE_10 },
                vec![
                    Node::leaf(
                        format!("{prefix}:avatar"),
                        Widget::Avatar {
                            initials: access::initials(&user.name, &user.email),
                            peer_index: ((idx + 1) % 5) as u8,
                            medium: false,
                            online: Some(true),
                            image: core.avatar_image(&user.picture),
                        },
                    ),
                    Node::with(
                        format!("{prefix}:meta"),
                        Widget::Stack { gap: 0. },
                        vec![text(&format!("{prefix}:name"), name), muted(&format!("{prefix}:email"), &user.email)],
                    ),
                    Node::leaf(
                        format!("{prefix}:activity"),
                        Widget::Badge { label: activity, tone: BadgeTone::Neutral, icon: None, dot: false },
                    ),
                ],
            ));
        }
        children.push(Node::with("lan:peers", Widget::Stack { gap: theme::SPACE_10 }, peer_rows));

        // Live blob transfer
        if !sess.progress.is_empty() || !sess.want.is_empty() {
            let received = sess.have.len();
            let total_media = (sess.have.len() + sess.want.len()).max(sess.progress.len());
            let done_bytes: u64 = sess.progress.values().map(|(done, _)| *done).sum();
            let total_bytes: u64 = sess.progress.values().map(|(_, total)| *total).sum();
            let pct = if total_bytes > 0 {
                ((done_bytes.saturating_mul(100) + total_bytes / 2) / total_bytes).min(100) as u8
            } else if total_media > 0 {
                ((received * 100 + total_media / 2) / total_media).min(100) as u8
            } else {
                0
            };
            let stats = format!("{} / {} MiB", format_mib(done_bytes), format_mib(total_bytes));
            let rec_s = received.to_string();
            let tot_s = total_media.to_string();
            children.push(Node::with(
                "lan:transfer",
                Widget::Stack { gap: theme::SPACE_10 },
                vec![
                    Node::with(
                        "lan:transfer:head",
                        Widget::Row { gap: theme::SPACE_12 },
                        vec![
                            text("lan:transfer:title", trf("Receiving {done} of {total} media", &[("done", &rec_s), ("total", &tot_s)])),
                            Node::with("lan:transfer:numbers", Widget::Row { gap: theme::SPACE_12 }, vec![
                                muted("lan:transfer:stats", stats),
                                text("lan:transfer:pct", format!("{pct}%")),
                            ]),
                        ],
                    ),
                    Node::leaf(
                        "lan:transfer:bar",
                        Widget::Slider {
                            label: String::new(),
                            value: f32::from(pct),
                            min: 0.0,
                            max: 100.0,
                            display: String::new(),
                            disabled: true,
                        },
                    ),
                ],
            ));
        }
    }

    // Join a teammate's board
    children.push(Node::with(
        "lan:join-band",
        Widget::Stack { gap: theme::SPACE_10 },
        vec![
            band_head("lan:join", &tr("Join a teammate's board"), tr("Paste an invite link").into_owned()),
            Node::with(
                "lan:join-row",
                Widget::Row { gap: theme::SPACE_8 },
                vec![
                    Node::leaf(
                        "lan:join-link",
                        Widget::Field {
                            label: String::new(),
                            value: core.sync.join_link.clone(),
                            placeholder: "https://miref.e18.us/b/…".into(),
                            max_len: 1024,
                            error: String::new(),
                            disabled: false,
                        },
                    ),
                    action_btn("lan:join", &tr("Join"), None, ButtonKind::Surface, core.sync.join_link.trim().is_empty()),
                ],
            ),
        ],
    ));

    // Advanced relay & device IDs
    let relay_url = id.map(|board| sync::config(core, board).relay_url).unwrap_or_default();
    let relay_value = core.sync.relay_draft.clone().unwrap_or_else(|| relay_url.clone());
    let mut node_items = Vec::new();
    let me = core.device.node_id();
    if !me.is_empty() {
        node_items.push(muted("lan:node:self", trf("This device: {id}", &[("id", &short_node(&me))])));
    }
    if let Some(sess) = session {
        for (node, user) in &sess.peers {
            let label = first_name(&user.name, &user.email);
            node_items.push(muted(&format!("lan:node:{node}"), format!("{label}: {}", short_node(node))));
        }
    }
    let mut adv_children = vec![
        band_head("lan:advanced", &tr("Advanced"), tr("Optional across separate networks").into_owned()),
        Node::leaf(
            "lan:relay-url",
            Widget::Field {
                label: tr("Relay URL, only needed across different networks").into_owned(),
                value: relay_value,
                placeholder: tr("Default (local Wi-Fi / LAN), n0 public relays, or https://relay…").into_owned(),
                max_len: 512,
                error: core.sync.relay_error.clone(),
                disabled: id.is_none(),
            },
        ),
    ];
    if let Some(err) = board_err {
        adv_children.push(Node::leaf(
            "lan:net-error",
            Widget::Text { text: err.to_owned(), tone: crate::ui::Tone::Error },
        ));
    }
    if !node_items.is_empty() {
        adv_children.push(Node::with("lan:nodes", Widget::Row { gap: theme::SPACE_14 }, node_items));
    }
    children.push(Node::with("lan:advanced", Widget::Stack { gap: theme::SPACE_10 }, adv_children));

    // Footer
    let (foot_label, foot_tone) = if board_err.is_some() {
        (tr("Connection error"), BadgeTone::Danger)
    } else if session.is_some() && sync::uses_relay(core, id) {
        (tr("Relay connection active"), BadgeTone::Live)
    } else if session.is_some() {
        (tr("Direct peer-to-peer connection active"), BadgeTone::Live)
    } else {
        (tr("LAN sync is off"), BadgeTone::Neutral)
    };
    children.push(Node::leaf("lan:foot-divider", Widget::Divider));
    children.push(Node::with(
        "lan:foot",
        Widget::Row { gap: theme::SPACE_12 },
        vec![
            Node::leaf(
                "lan:foot-status",
                Widget::Badge {
                    label: foot_label.into_owned(),
                    tone: foot_tone,
                    icon: Some("lan-wifi.svg".into()),
                    dot: false,
                },
            ),
            action_btn("lan:done", &tr("Done"), None, ButtonKind::Surface, false),
        ],
    ));

    Some(Node::with("lan", Widget::Dialog { title: tr("LAN sync").into_owned() }, children))
}

/// Toggle hosting, join a link, update relay URL, or leave the current session.
pub fn handle(core: &mut Core, id: &str, value: Value) -> Vec<Effect> {
    if core.dialog != Some(Panel::Lan) {
        return vec![];
    }
    if matches!(id, "lan" | "lan:done") && value == Value::Click {
        core.sync.relay_draft = None;
        core.sync.relay_error.clear();
        core.dialog = None;
        return vec![Effect::View];
    }
    if id == "lan:join-link" {
        if let Value::Text(link) = value {
            core.sync.join_link = link.chars().take(1024).collect();
        }
        return vec![Effect::View];
    }
    if id == "lan:join" && value == Value::Click {
        let raw = core.sync.join_link.trim().to_owned();
        if raw.is_empty() {
            return vec![];
        }
        // Route the pasted invitation through the tab destination chooser; a single-board core
        // still joins directly.
        let effects = core.open_or_intent(
            crate::OpenSource::Link(raw),
            crate::OpenDisposition::Default,
        );
        if !effects.iter().any(|e| matches!(e, Effect::Error(_))) {
            core.sync.join_link.clear();
        }
        return effects;
    }
    let Some(board) = core.board_id.clone() else {
        return vec![];
    };
    match (id, value) {
        ("lan:enabled", Value::Bool(true)) => {
            core.sync.auto_host_failed.remove(&board);
            sync::host(core, &board)
        }
        ("lan:retry", Value::Click) => crate::auth::retry(core),
        ("lan:retry-connect", Value::Click) => sync::retry_connect(core, &board),
        ("lan:enabled", Value::Bool(false)) | ("lan:leave", Value::Click) => sync::leave(core, &board),
        ("lan:copy-link", Value::Click) => link(core)
            .map(|url| {
                toasts::push_notice(
                    core,
                    tr("Link copied"),
                    tr("Send the link to the people you want to invite."),
                );
                vec![Effect::Copy(url), Effect::Notice(tr("Link copied").into_owned()), Effect::View]
            })
            .unwrap_or_default(),
        ("lan:relay-url", Value::Text(url)) => sync::set_relay_url(core, &board, &url),
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::tests::{core as access_core, shared};
    use crate::access::Role;
    use crate::doc::Board;
    use crate::net::{PeerUser, Presence};

    #[test]
    fn lan_dialog_matches_demo_peers_transfer_and_controls() {
        let mut core = access_core(7);
        core.board_id = Some("board-1".into());
        core.board = Some(Board::from_items("9682 Art direction", vec![], 1).unwrap());
        shared(&mut core, "peer-ana", Role::Editor);
        let mut sess = sync::Session::default();
        sess.peers.insert(
            "9b2e1d7a0c4f8e11".into(),
            PeerUser {
                name: "Ana Nguyen".into(), email: "ana.nguyen@example.com".into(), ..Default::default()
            },
        );
        sess.presence.insert(
            "9b2e1d7a0c4f8e11".into(),
            Presence { selection: vec!["a".into(), "b".into(), "c".into()], ..Default::default() },
        );
        sess.peers.insert(
            "3c7f5a9d2e1b0a22".into(),
            PeerUser {
                name: "Linh Vo".into(), email: "linh.vo@example.com".into(), ..Default::default()
            },
        );
        for i in 0..14 {
            sess.have.insert(format!("h{i}"));
        }
        for i in 0..4 {
            sess.want.insert(format!("w{i}"));
        }
        sess.progress.insert("w0".into(), (19_293_798, 24_746_394));
        core.sync.sessions.insert("board-1".into(), sess);
        core.dialog = Some(Panel::Lan);

        let tree = build(&core).unwrap();
        assert!(matches!(&tree.widget, Widget::Dialog { title } if title == "LAN sync"));
        assert!(matches!(
            &tree.find("lan:enabled").unwrap().widget,
            Widget::Toggle { label, value: true, .. } if label == "Local network sync"
        ));
        assert!(matches!(
            &tree.find("lan:state").unwrap().widget,
            Widget::Badge { label, tone: BadgeTone::Live, dot: true, .. }
                if label == "Sharing is on. 2 teammates connected on LAN."
        ));
        assert!(matches!(
            &tree.find("lan:peer:9b2e1d7a0c4f8e11:activity").unwrap().widget,
            Widget::Badge { label, .. } if label == "3 selected"
        ));
        assert!(matches!(
            &tree.find("lan:peer:3c7f5a9d2e1b0a22:activity").unwrap().widget,
            Widget::Badge { label, .. } if label == "Viewing"
        ));
        assert!(matches!(
            &tree.find("lan:transfer:title").unwrap().widget,
            Widget::Text { text, .. } if text == "Receiving 14 of 18 media"
        ));
        assert!(matches!(
            &tree.find("lan:transfer:stats").unwrap().widget,
            Widget::Text { text, .. } if text == "18.4 / 23.6 MiB"
        ));
        assert!(matches!(
            &tree.find("lan:transfer:pct").unwrap().widget,
            Widget::Text { text, .. } if text == "78%"
        ));
        assert!(matches!(
            &tree.find("lan:foot-status").unwrap().widget,
            Widget::Badge { label, icon, .. }
                if label == "Direct peer-to-peer connection active" && icon.as_deref() == Some("lan-wifi.svg")
        ));

        handle(&mut core, "lan:relay-url", Value::Text("https://relay.example.com".into()));
        assert_eq!(sync::config(&core, "board-1").relay_url, "https://relay.example.com");

        // Zero connected peers renders an explicit empty state instead of a blank band.
        core.sync.sessions.get_mut("board-1").unwrap().peers.clear();
        let empty_tree = build(&core).unwrap();
        assert!(empty_tree.find("lan:peers:empty").is_some());
        assert!(empty_tree.find("lan:firewall-hint").is_none());

        // Firewall hint appears only when firewall is reported blocked and no peers are connected.
        let fx = sync::on_net(&mut core, crate::net::In::FirewallBlocked(true));
        assert!(fx.contains(&Effect::View));
        let fw_tree = build(&core).unwrap();
        assert!(fw_tree.find("lan:firewall-hint").is_some());

        core.sync.sessions.get_mut("board-1").unwrap().peers.insert(
            "9b2e1d7a0c4f8e11".into(),
            PeerUser { name: "Ana Nguyen".into(), email: "ana.nguyen@example.com".into(), ..Default::default() },
        );
        assert!(build(&core).unwrap().find("lan:firewall-hint").is_none());
    }

    #[test]
    fn lan_join_link_is_live_and_enables_join_while_typing() {
        assert!(crate::ui::field_is_live("lan:join-link"));
        let mut core = access_core(7);
        core.dialog = Some(Panel::Lan);
        let before = build(&core).unwrap();
        assert!(matches!(
            before.find("lan:join").unwrap().widget,
            Widget::ActionButton { disabled: true, .. }
        ));
        handle(&mut core, "lan:join-link", Value::Text("miref://board/b1?peer=abc".into()));
        let after = build(&core).unwrap();
        assert!(matches!(
            after.find("lan:join").unwrap().widget,
            Widget::ActionButton { disabled: false, .. }
        ));
    }
}
