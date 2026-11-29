/* Apply the saved theme before the stylesheet loads. External so a
   `script-src 'self'` policy does not block it (and the page does not flash
   dark for a visitor who chose the light theme). */
try {
  if (localStorage.getItem("miref:site-theme") === "light") {
    document.documentElement.dataset.theme = "light";
  }
} catch {
  /* Storage can be disabled in private mode; the dark default stays. */
}
