//! One core runs the account work (`akey`, `devsync`), the others show it.
//!
//! The desktop app has one [`Core`] per tab. If each of them asked for the account key, listed the boards and uploaded
//! closed ones, they would undo each other's work (the keeper keeps one request per device). The shell therefore names
//! one core the lead ([`In::Role`]). Only the lead gets the keeper frames that belong to no board and only it runs the
//! upload queue. After a change it sends its [`View`] to the others; a click in another tab goes to the lead as a
//! [`Cmd`]. A core that never hears of a role leads (web, headless host, tests).

use crate::i18n::tr;
use crate::{Core, Effect, OpenDisposition, OpenSource, akey, auth, devsync};

/// What another tab asks the lead to do.
#[derive(Clone, PartialEq, Eq)]
pub enum Cmd {
    RequestKey,
    EnterCode(String),
    Approve([u8; 16]),
    Refuse([u8; 16]),
    MarkCodeSaved,
    Refresh,
    AnswerClaim(bool),
    SaveOnlineAgain(String),
    StopSavingOnline(String),
    OpenRemote([u8; 16]),
    Delete(String, devsync::DeleteMode),
    ShowHidden,
}

impl std::fmt::Debug for Cmd {
    /// Never prints a recovery code.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Cmd::RequestKey => "RequestKey",
            Cmd::EnterCode(_) => "EnterCode(..)",
            Cmd::Approve(_) => "Approve",
            Cmd::Refuse(_) => "Refuse",
            Cmd::MarkCodeSaved => "MarkCodeSaved",
            Cmd::Refresh => "Refresh",
            Cmd::AnswerClaim(_) => "AnswerClaim",
            Cmd::SaveOnlineAgain(_) => "SaveOnlineAgain",
            Cmd::StopSavingOnline(_) => "StopSavingOnline",
            Cmd::OpenRemote(_) => "OpenRemote",
            Cmd::Delete(..) => "Delete",
            Cmd::ShowHidden => "ShowHidden",
        })
    }
}

/// The lead's state, as the other tabs show it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// Google account the view belongs to.
    pub(crate) sub: String,
    pub(crate) key: Option<auth::AccountKey>,
    pub(crate) akey: akey::View,
    pub(crate) devsync: devsync::View,
}

/// From the shell.
#[derive(Clone, Debug, PartialEq)]
pub enum In {
    /// Sent to every core when a tab opens or closes a board, and when tabs come and go.
    Role {
        /// This core runs the account work.
        lead: bool,
        /// There are other cores to send the view to.
        others: bool,
        /// Boards open in the other tabs: not for the upload queue.
        open: Vec<String>,
    },
    /// A click in another tab (lead only).
    Cmd(Cmd),
    /// The lead's state (others only).
    View(Box<View>),
}

/// To the shell.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// For the lead.
    Cmd(Cmd),
    /// For every other core; the shell also keeps the last one for a core that joins later.
    View(Box<View>),
}

/// This core's part.
#[derive(Default)]
pub struct State {
    follows: bool,
    others: bool,
    open: Vec<String>,
    sent: View,
    /// A view that came before this tab heard of the account it is about.
    early: Option<Box<View>>,
    /// A board of another device that was clicked in this tab: it opens here once it is on this device.
    opens: Option<Awaited>,
    /// A board whose online copy was asked to be deleted in this tab.
    deletes: Option<Awaited>,
}

struct Awaited {
    keep: [u8; 16],
    board: String,
    /// The lead was seen working on it.
    begun: bool,
}

/// This core runs the account work.
pub fn leads(core: &Core) -> bool {
    !core.hub.follows
}

/// `board` is open in another tab, whose core keeps it online.
pub fn open_elsewhere(core: &Core, board: &str) -> bool {
    core.hub.open.iter().any(|b| b == board)
}

fn sub(core: &Core) -> &str {
    core.auth.user.as_ref().map_or("", |u| u.sub.as_str())
}

/// This tab shows another account now (`""`: signed out): drop what it knew of the previous one.
pub(crate) fn forget(core: &mut Core, sub: &str) -> Vec<Effect> {
    cut!();
    core.akey.set_follower(sub);
    core.devsync.view = devsync::View::default();
    core.auth.account_key = None;
    (core.hub.opens, core.hub.deletes) = (None, None);
    // A switch passes through "signed out": the early view waits for the account it names.
    match core.hub.early.take_if(|view| !sub.is_empty() && view.sub == sub) {
        Some(view) => show(core, *view),
        // The caller redraws.
        _ => Vec::new(),
    }
}

fn show(core: &mut Core, view: View) -> Vec<Effect> {
    let View { key, akey, devsync, .. } = view;
    core.auth.account_key = key;
    core.akey.view = akey;
    devsync::take_view(core, devsync);
    let mut effects = settle(core, None);
    effects.push(Effect::View);
    effects
}

/// `Some` with the effect to return when this core does not lead.
pub(crate) fn forward(core: &Core, cmd: Cmd) -> Option<Vec<Effect>> {
    cut!();
    (!leads(core)).then(|| vec![Effect::Account(Out::Cmd(cmd))])
}

/// This tab opens the board of `keep` when it is on this device ([`settle`]).
pub(crate) fn await_board(core: &mut Core, keep: [u8; 16]) {
    cut!();
    let board = core.devsync.view.remote.iter().find(|r| r.keep == keep).map(|r| r.board.clone());
    core.hub.opens = board.map(|board| Awaited { keep, board, begun: false });
}

/// This tab says when the online copy of `board` could not be deleted.
pub(crate) fn await_delete(core: &mut Core, board: &str) {
    cut!();
    core.hub.deletes = Some(Awaited { keep: [0; 16], board: board.into(), begun: !core.hub.follows });
}

/// What this tab waits for is done, or failed: open the board, or say it. `why` is what the lead knows about a board
/// that could not be opened.
pub(crate) fn settle(core: &mut Core, why: Option<(std::borrow::Cow<'static, str>, std::borrow::Cow<'static, str>)>) -> Vec<Effect> {
    cut!();
    let mut effects = Vec::new();
    let opening = core.devsync.view.opening;
    if let Some(a) = core.hub.opens.as_mut() {
        a.begun |= opening == Some(a.keep) || !core.hub.follows;
        if opening != Some(a.keep) {
            let (board, begun) = (a.board.clone(), a.begun);
            if why.is_none() && devsync::local_board_here(core, &board) {
                core.hub.opens = None;
                // Another tab may have written them.
                crate::keep::reload(core, &board);
                crate::library::invalidate_cache(core);
                effects.extend(core.open_or_intent(OpenSource::Board(board), OpenDisposition::Default));
            } else if begun {
                core.hub.opens = None;
                let (title, text) = why.unwrap_or_else(||
                    (tr("Could not open this board"), tr("Check your connection and try again.")));
                crate::panels::toasts::push_error(core, title, text);
                effects.push(Effect::View);
            }
        }
    }
    let deleting = core.devsync.view.deleting.clone();
    if let Some(a) = core.hub.deletes.as_mut() {
        a.begun |= deleting.as_ref() == Some(&a.board);
        if a.begun && deleting.as_ref() != Some(&a.board) {
            let board = a.board.clone();
            core.hub.deletes = None;
            if devsync::local_board_here(core, &board) {
                crate::panels::toasts::push_error(core, tr("Online copy not deleted"),
                    tr("Nothing was deleted. Check your connection and try again."));
                effects.push(Effect::View);
            } else {
                devsync::said_deleted(core, &board, true);
                effects.push(Effect::View);
            }
        }
    }
    effects
}

pub(crate) fn on_in(core: &mut Core, incoming: In) -> Vec<Effect> {
    cut!();
    match incoming {
        In::Role { lead, others, open } => {
            let starts = lead && !leads(core);
            core.hub.follows = !lead;
            core.hub.others = others;
            core.hub.open = open;
            // Send the whole view again: a new core may have joined.
            core.hub.sent = View::default();
            if starts && core.auth.user.is_some() { akey::start(core) } else { Vec::new() }
        }
        In::View(view) if !leads(core) => {
            if view.sub == sub(core) {
                core.hub.early = None;
                return show(core, *view);
            }
            core.hub.early = Some(view);
            Vec::new()
        }
        In::Cmd(cmd) if leads(core) => match cmd {
            Cmd::RequestKey => akey::request_key(core),
            // The tab that took the code checked it already.
            Cmd::EnterCode(code) => akey::enter_code(core, &code).unwrap_or_default(),
            Cmd::Approve(id) => akey::approve(core, id),
            Cmd::Refuse(id) => akey::refuse(core, id),
            Cmd::MarkCodeSaved => akey::mark_code_saved(core),
            Cmd::Refresh => devsync::refresh(core),
            Cmd::AnswerClaim(yes) => devsync::answer_claim(core, yes),
            Cmd::SaveOnlineAgain(board) => devsync::save_online_again(core, &board),
            Cmd::StopSavingOnline(board) => devsync::stop_saving_online(core, &board),
            Cmd::OpenRemote(keep) => devsync::open_here(core, keep),
            Cmd::Delete(board, mode) => devsync::delete_for(core, &board, mode),
            Cmd::ShowHidden => devsync::show_hidden(core),
        },
        // Sent before the roles changed.
        In::View(_) | In::Cmd(_) => Vec::new(),
    }
}

/// The view for the other cores when it changed since the last one.
pub(crate) fn changed(core: &mut Core) -> Option<Effect> {
    cut!();
    if !core.hub.others || !leads(core) {
        return None;
    }
    let sent = &core.hub.sent;
    if sent.sub == sub(core) && sent.key == core.auth.account_key && sent.akey == core.akey.view && sent.devsync == core.devsync.view {
        return None;
    }
    let view = View {
        sub: sub(core).to_owned(),
        key: core.auth.account_key.clone(),
        akey: core.akey.view.clone(),
        devsync: core.devsync.view.clone(),
    };
    core.hub.sent = view.clone();
    Some(Effect::Account(Out::View(Box::new(view))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Event, Store};

    struct NullStore;
    impl Store for NullStore {
        fn read(&self, _: &str) -> Option<Vec<u8>> {
            None
        }
        fn write(&self, _: &str, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn core(lead: bool) -> Core {
        let mut core = Core::new(Box::new(NullStore), 1);
        send(&mut core, In::Role { lead, others: true, open: vec!["b2".into()] });
        core
    }

    fn send(core: &mut Core, incoming: In) -> Vec<Effect> {
        core.dispatch(Event::Account(incoming), &Default::default())
    }

    fn out(fx: &[Effect]) -> Option<Out> {
        fx.iter().find_map(|e| match e {
            Effect::Account(out) => Some(out.clone()),
            _ => None,
        })
    }

    #[test]
    fn the_lead_shares_its_state_once_and_others_send_clicks_to_it() {
        let (mut lead, mut other) = (core(true), core(false));
        assert!(leads(&lead) && !leads(&other) && open_elsewhere(&lead, "b2") && !open_elsewhere(&lead, "b1"));
        lead.auth.account_key = Some(auth::AccountKey { key: [7; 32], key_gen: 1 });
        lead.devsync.view.unreadable = 2;
        let fx = send(&mut lead, In::Cmd(Cmd::MarkCodeSaved));
        let Some(Out::View(view)) = out(&fx) else { panic!("{fx:?}") };
        send(&mut other, In::View(view));
        assert_eq!(other.auth.account_key, lead.auth.account_key);
        assert_eq!((devsync::unreadable(&other), akey::code_saved(&other)), (2, true));
        assert_eq!(out(&send(&mut lead, In::Cmd(Cmd::Refresh))), None, "nothing changed");
        assert_eq!(out(&akey::approve(&mut other, [3; 16])), Some(Out::Cmd(Cmd::Approve([3; 16]))));
        // A tab that joins gets the state again.
        assert!(out(&send(&mut lead, In::Role { lead: true, others: true, open: vec![] })).is_some());
    }

    #[test]
    fn a_tab_never_shows_the_key_of_another_account() {
        let user = |sub: &str| Some(auth::User { sub: sub.into(), email: format!("{sub}@x.y"), ..Default::default() });
        let view = |sub: &str, byte: u8| {
            let key = Some(auth::AccountKey { key: [byte; 32], key_gen: 1 });
            In::View(Box::new(View { sub: sub.into(), key, ..Default::default() }))
        };
        let mut tab = core(false);
        auth::apply_shared(&mut tab, user("a"), "app");
        send(&mut tab, view("a", 1));
        assert!(tab.auth.account_key.is_some());
        auth::apply_shared(&mut tab, user("b"), "app");
        assert_eq!(tab.auth.account_key, None, "switched");
        send(&mut tab, view("a", 1));
        assert_eq!(tab.auth.account_key, None, "late view of the old account");
        // The view of a new account may come before the tab hears of the switch.
        send(&mut tab, view("c", 3));
        auth::apply_shared(&mut tab, user("c"), "app");
        assert_eq!(tab.auth.account_key.as_ref().map(|k| k.key), Some([3; 32]));
        auth::apply_shared(&mut tab, None, "app");
        assert_eq!(tab.auth.account_key, None);
    }

    #[test]
    fn a_core_without_a_role_leads_and_sends_nothing() {
        let mut core = Core::new(Box::new(NullStore), 1);
        core.devsync.view.unreadable = 1;
        assert!(leads(&core));
        assert_eq!(out(&send(&mut core, In::Cmd(Cmd::Refresh))), None);
    }

    #[test]
    fn debug_never_prints_the_key_or_a_code() {
        let view = View { key: Some(auth::AccountKey { key: [201; 32], key_gen: 1 }), ..Default::default() };
        let text = format!("{view:?} {:?}", Cmd::EnterCode("SECRET".into()));
        assert!(!text.contains("201") && !text.contains("SECRET"), "{text}");
    }
}
