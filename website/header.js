/* Shared compact site header: menu sheet and phone-only link sharing. */
(() => {
  const button = document.querySelector(".menu-toggle");
  const panel = document.querySelector(".header-panel");
  if (!button || !panel) return;
  document.documentElement.classList.add("js");
  const compact = matchMedia("(max-width: 600px), (max-height: 479.98px)");
  const phone = /Android|iPhone|iPad|iPod|Mobile/i.test(navigator.userAgent);
  if (phone) document.documentElement.classList.add("phone-device");

  function closeMenu() {
    if (!panel.classList.contains("is-open")) return;
    panel.classList.remove("is-open");
    button.setAttribute("aria-expanded", "false");
    button.setAttribute("aria-label", "Open menu");
    if (compact.matches) button.focus();
  }
  button.addEventListener("click", () => {
    if (panel.classList.contains("is-open")) { closeMenu(); return; }
    panel.classList.add("is-open");
    button.setAttribute("aria-expanded", "true");
    button.setAttribute("aria-label", "Close menu");
    panel.querySelector("a")?.focus();
    // The theme switch measures its thumb from layout dimensions. Repaint it
    // after the sheet becomes visible; measuring while display:none yields 0.
    window.dispatchEvent(new Event("resize"));
  });
  document.addEventListener("keydown", (event) => { if (event.key === "Escape") closeMenu(); });
  document.addEventListener("click", (event) => { if (!panel.contains(event.target) && !button.contains(event.target)) closeMenu(); });
  panel.querySelectorAll("a").forEach((link) => link.addEventListener("click", closeMenu));
  compact.addEventListener("change", () => { if (!compact.matches) closeMenu(); });

  const share = document.querySelector("[data-mobile-share]");
  const status = document.querySelector("[data-mobile-share-status]");
  if (!phone || !share || !status) return;
  share.addEventListener("click", async () => {
    const data = { title: "MiRef", text: "MiRef runs on macOS and Windows.", url: location.href };
    try {
      if (navigator.share) {
        await navigator.share(data);
        status.textContent = "Ready to open on your computer.";
      } else if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(location.href);
        status.textContent = "Link copied. Open it on your computer.";
      } else {
        status.textContent = "Copy this page's URL and open it on your computer.";
      }
    } catch (error) {
      if (error.name !== "AbortError") status.textContent = "Copy this page's URL and open it on your computer.";
    }
  });
})();
