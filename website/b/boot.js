// The /b/<id> page: the card that opens a board in MiRef, and the switch into the web viewer.
// Moved out of index.html so the page runs under a CSP without inline script (spec 6.6).
// The card's few strings stay English (spec 6.3); everything inside the viewer comes from the core.
(function () {
  try { if (localStorage.getItem("miref:site-theme") === "light") document.documentElement.dataset.theme = "light"; } catch (e) {}

  var CHOICE = "miref:b-open"; // "browser" once the person chose to open it in the browser on a desktop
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
    return { base: meta.content, build: meta.getAttribute("data-build"), entry: meta.getAttribute("data-entry"), css: meta.getAttribute("data-css") };
  }

  function setBusy(title) {
    $("title").textContent = title;
    $("title").className = "invite-busy";
    $("lead").hidden = true;
    ["open", "copy", "view", "guest-note", "link"].forEach(function (id) { $(id).hidden = true; });
  }

  // The contract with the viewer bundle (web/src/app/boot.ts).
  var boot = {
    base: "",
    build: "",
    // Ask the display name once; resolves with the trimmed name (the default when left empty).
    askName: function (fallback) {
      return new Promise(function (resolve) {
        var form = $("name-form"), input = $("guest-name");
        $("title").textContent = "Open the board";
        $("title").className = "";
        input.value = fallback;
        form.hidden = false;
        try { input.focus(); input.select(); } catch (e) {}
        form.addEventListener("submit", function onSubmit(ev) {
          ev.preventDefault();
          form.removeEventListener("submit", onSubmit);
          form.hidden = true;
          setBusy("Opening the board");
          resolve((input.value || "").trim().slice(0, 64) || fallback);
        });
      });
    },
    // The viewer is drawing: the card goes away.
    hide: function () { document.querySelector("main.invite").style.display = "none"; },
    // The viewer could not start (old browser, failed download).
    fail: function () {
      document.querySelector("main.invite").style.display = "";
      $("title").textContent = "This browser could not open the board";
      $("title").className = "";
      $("lead").textContent = "Reload the page, try another browser, or open the link in MiRef.";
      $("lead").className = "invite-error";
      $("lead").hidden = false;
      $("name-form").hidden = true;
      $("open").hidden = false;
    }
  };

  function startViewer(info) {
    if (started) return;
    started = true;
    setBusy("Opening the board");
    boot.base = info.base;
    boot.build = info.build;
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
    var title = $("title"), lead = $("lead");
    var open = $("open"), copy = $("copy"), view = $("view");
    var box = $("link");
    if (!valid || !/[#&]t=/.test(location.hash)) {
      title.textContent = "This invite link is incomplete";
      lead.textContent = "Ask the person who shared the board to copy the link again.";
      lead.className = "invite-error";
      open.hidden = true; copy.hidden = true;
      return;
    }
    // The one fragment check outside the core: guest links (l= and s=) can open in the browser.
    var guest = /[#&]l=/.test(location.hash) && /[#&]s=/.test(location.hash);
    var info = viewerInfo();
    var phone = isPhone();
    open.href = app;
    open.addEventListener("click", function () { remember("app"); });
    box.textContent = web; box.hidden = false;
    copy.addEventListener("click", function () {
      var done = function () { copy.textContent = "Copied"; };
      if (navigator.clipboard) navigator.clipboard.writeText(web).then(done, function () {});
    });
    if (info && guest) {
      if (phone || remembered() === "browser") { startViewer(info); return; }
      view.hidden = false;
      view.addEventListener("click", function () { remember("browser"); startViewer(info); });
    } else if (info) {
      $("guest-note").hidden = false;
    }
    // Try the app once on a desktop; browsers ask before handing the link to it.
    if (!phone) setTimeout(function () { if (!started) location.href = app; }, 300);
  });
})();
