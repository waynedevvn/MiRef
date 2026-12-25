// The /b/<id> page: the card that opens a board in MiRef, and the switch into the web viewer.
// Moved out of index.html so the page runs under a CSP without inline script (spec 6.6).
// The card's few strings stay English (spec 6.3); everything inside the viewer comes from the core.
(function () {
  try { if (localStorage.getItem("miref:site-theme") === "light") document.documentElement.dataset.theme = "light"; } catch (e) {}

  var CHOICE = "miref:b-open"; // "browser" or "app": what the person chose last time on a desktop
  var started = false;

  function remember(value) { try { localStorage.setItem(CHOICE, value); } catch (e) {} }
  function remembered() { try { return localStorage.getItem(CHOICE); } catch (e) { return null; } }

  // Phones and tablets (iPadOS reports a Mac with touch) open the viewer at once.
  function isPhone() {
    var nav = navigator;
    return /Android|iPhone|iPad|iPod|Mobile/i.test(nav.userAgent) || (nav.maxTouchPoints > 1 && /Mac/.test(nav.platform));
  }

  function $(id) { return document.getElementById(id); }

  function viewerInfo() {
    var meta = document.querySelector('meta[name="miref-web"]');
    if (!meta || !meta.content || !meta.getAttribute("data-entry")) return null;
    return { base: meta.content, build: meta.getAttribute("data-build"), entry: meta.getAttribute("data-entry"), css: meta.getAttribute("data-css"), size: Number(meta.getAttribute("data-size")) || 0 };
  }

  // One heading, one line and the look of the board mark ("is-opening", "is-problem" or nothing).
  function say(title, lead, look) {
    $("title").textContent = title;
    $("lead").textContent = lead;
    $("card").className = "invite-card " + (look || "");
    $("bar").hidden = true;
  }

  function setBusy(title) {
    say(title, "Loading MiRef…", "is-opening");
    $("bar").hidden = false;
    ["actions", "foot"].forEach(function (id) { $(id).hidden = true; });
  }

  // The link was copied on a computer that shares on its own network only: it holds addresses there (an inviter's
  // 32-byte id, a count, then addresses with the Internet one, kind 0, first) and names no online copy.
  function nearbyOnly(hash) {
    var ticket = (/[#&]t=([0-9a-f]+)/i.exec(hash) || [])[1] || "";
    return ticket.length > 68 && ticket.slice(64, 66) !== "00" && ticket.slice(66, 68) !== "00" && !/[#&]k=/.test(hash);
  }

  // The app's typeface, so the text keeps its shape when the viewer takes over (it loads the same files).
  function loadFonts(base) {
    if (typeof FontFace === "undefined" || !document.fonts) return;
    [["Medium", "500"], ["SemiBold", "600"], ["Bold", "700"]].forEach(function (f) {
      var face = new FontFace("Plus Jakarta Sans", "url(" + base + "fonts/PlusJakartaSans-" + f[0] + ".ttf)", { weight: f[1], display: "swap" });
      document.fonts.add(face);
      face.load().catch(function () {});
    });
  }

  // The contract with the viewer bundle (web/src/app/boot.ts).
  var boot = {
    base: "",
    build: "",
    size: 0,
    done: 0,
    // How much of MiRef itself is here (0 to 1). Until the first bytes the bar only moves.
    progress: function (done) {
      boot.done = done;
      var percent = Math.round(done * 100);
      $("bar").className = "invite-bar is-known";
      $("bar-fill").style.width = percent + "%";
      if (!$("bar").hidden) $("lead").textContent = percent < 100 ? "Loading MiRef " + percent + "%" : "Almost there…";
    },
    askGuestName: false,
    // Ask the display name once; resolves with the trimmed name (the default when left empty).
    askName: function (fallback) {
      return new Promise(function (resolve) {
        var form = $("name-form"), input = $("guest-name");
        say("What's your name?", "Others on the board see it.");
        input.value = "";
        form.hidden = false;
        try { input.focus(); input.select(); } catch (e) {}
        form.addEventListener("submit", function onSubmit(ev) {
          ev.preventDefault();
          form.removeEventListener("submit", onSubmit);
          form.hidden = true;
          setBusy("Opening board…");
          if (boot.done) boot.progress(boot.done); // it loaded on while the name was typed
          resolve((input.value || "").trim().slice(0, 64) || fallback);
        });
      });
    },
    // The viewer is drawing: the card goes away.
    hide: function () { document.querySelector("main.invite").style.display = "none"; },
    // The viewer could not start (old browser, failed download).
    fail: function () {
      document.querySelector("main.invite").style.display = "";
      say("Can't open board", "Try another browser or open it in MiRef.", "is-problem is-bad");
      $("name-form").hidden = true;
      $("view").hidden = true;
      $("actions").hidden = false;
      $("foot").hidden = false;
    }
  };

  function startViewer(info, guest) {
    if (started) return;
    started = true;
    setBusy("Opening board…");
    boot.base = info.base;
    boot.build = info.build;
    boot.size = info.size;
    boot.askGuestName = guest;
    window.mirefBoot = boot;
    if (info.css) {
      var link = document.createElement("link");
      link.rel = "stylesheet";
      link.href = info.base + info.css;
      document.head.appendChild(link);
    }
    import(info.base + info.entry).catch(function () { boot.fail(); });
  }

  document.addEventListener("DOMContentLoaded", function () {
    var id = location.pathname.replace(/^\/b\/?/, "").replace(/\/+$/, "");
    var valid = /^[A-Za-z0-9_-]{1,64}$/.test(id);
    var web = location.origin + "/b/" + id + location.hash;
    var app = "miref://b/" + id + location.hash;
    var open = $("open"), copy = $("copy"), view = $("view");
    var info = viewerInfo();
    if (info) loadFonts(info.base);
    // No board in the address: the list of boards shared with this browser.
    if (!id && info) { startViewer(info, false); return; }
    if (!valid || !/[#&]t=/.test(location.hash)) {
      say("Link incomplete", "Ask for the link again.", "is-problem");
      $("actions").hidden = true; copy.hidden = true;
      return;
    }
    // Only guest links need a display name before the viewer opens.
    var guest = /[#&]l=/.test(location.hash) && /[#&]s=/.test(location.hash);
    var phone = isPhone();
    open.href = app;
    open.addEventListener("click", function () { remember("app"); });
    copy.addEventListener("click", function () {
      var done = function () { copy.textContent = "Copied"; };
      if (navigator.clipboard) navigator.clipboard.writeText(web).then(done, function () {});
    });
    if (info) {
      // Phones have no app: open the viewer. A computer always gets the choice (people with MiRef installed
      // must never be dropped into the browser because they once picked it).
      // `?web`: opened from that list, so already in the browser.
      if (phone || /^\?web\b/.test(location.search)) { startViewer(info, guest); return; }
      view.hidden = false;
      view.addEventListener("click", function () { remember("browser"); startViewer(info, guest); });
    }
    var nearby = nearbyOnly(location.hash);
    if (nearby) say("You're invited to a board", "It only opens on the owner's network.", "is-problem");
    var opensApp = !phone && remembered() === "app";
    // Someone who uses the app, or a link that needs the owner's network: the app comes first.
    if (opensApp || nearby) {
      view.className = "invite-button";
      open.className = "invite-button is-first";
    }
    // Only a visitor who chose the app before gets it opened for them; the card stays as the visible fallback.
    if (opensApp) {
      if (!nearby) say("Opening in MiRef…", "Not opening? Try again below.", "is-opening");
      setTimeout(function () { if (!started) location.href = app; }, 300);
    }
  });
})();
