/* MiRef theme switch: a radiogroup of theme buttons with a moving highlight.
   Loaded by the homepage and the licence page, so both share one implementation.
   Theme choice is applied here and announced with a `miref:themechange` event;
   page-specific work (the homepage's light gallery artwork) listens for it. */
(() => {
  const storageKey = "miref:site-theme";
  const root = document.documentElement;

  function storedTheme() {
    try {
      return localStorage.getItem(storageKey);
    } catch {
      return null;
    }
  }

  function storeTheme(theme) {
    try {
      localStorage.setItem(storageKey, theme);
    } catch {
      /* Storage can be disabled in private mode; the choice still applies now. */
    }
  }

  function applyTheme(theme) {
    root.dataset.theme = theme;
    document
      .querySelector('meta[name="theme-color"]')
      ?.setAttribute("content", theme === "light" ? "#e8ecf2" : "#16171a");
    document.dispatchEvent(new CustomEvent("miref:themechange", { detail: { theme } }));
  }

  function mount(group) {
    const options = [...group.querySelectorAll(".theme-switch__option")];
    if (!options.length) return;
    const thumb = group.querySelector(".theme-switch__thumb");
    const first = storedTheme() === "light" ? "light" : "dark";
    let current = Math.max(0, options.findIndex((option) => option.dataset.value === first));

    function paint(animate) {
      options.forEach((option, index) => {
        option.setAttribute("aria-checked", String(index === current));
        option.tabIndex = index === current ? 0 : -1;
      });
      const option = options[current];
      if (!thumb || !option) return;
      if (!animate) thumb.style.transition = "none";
      thumb.style.setProperty("--thumb-x", `${option.offsetLeft}px`);
      thumb.style.setProperty("--thumb-w", `${option.offsetWidth}px`);
      if (!animate) {
        void thumb.offsetWidth;
        thumb.style.transition = "";
      }
    }

    function select(index, focus) {
      if (focus) options[index].focus();
      if (index === current) return;
      current = index;
      paint(true);
      applyTheme(options[index].dataset.value);
      storeTheme(options[index].dataset.value);
    }

    options.forEach((option, index) => {
      option.addEventListener("click", () => select(index));
      option.addEventListener("keydown", (event) => {
        let next = null;
        if (event.key === "ArrowRight" || event.key === "ArrowDown") next = (index + 1) % options.length;
        else if (event.key === "ArrowLeft" || event.key === "ArrowUp") next = (index - 1 + options.length) % options.length;
        else if (event.key === "Home") next = 0;
        else if (event.key === "End") next = options.length - 1;
        if (next === null) return;
        event.preventDefault();
        select(next, true);
      });
    });

    // The highlight is sized from the real buttons, so re-measure after a
    // resize or a late webfont; an early measurement would be the wrong width.
    const reposition = () => paint(false);
    addEventListener("resize", reposition);
    document.fonts?.ready?.then(reposition);

    paint(false);
    applyTheme(options[current].dataset.value);
  }

  document.querySelectorAll("[data-theme-switch]").forEach(mount);
})();
