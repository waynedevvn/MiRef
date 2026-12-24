//! Renders `ref_core::theme` tokens as `:root` CSS custom properties matching `web/src/styles/tokens.css`.
use ref_core::{Core, theme};
use std::fmt::Write as _;

fn css_color(rgba: u32) -> String {
    let r = (rgba >> 24) & 0xff;
    let g = (rgba >> 16) & 0xff;
    let b = (rgba >> 8) & 0xff;
    let a = rgba & 0xff;
    if a == 0xff {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        let alpha = (a as f64 / 255.0 * 1000.0).round() / 1000.0;
        format!("rgba({r}, {g}, {b}, {alpha})")
    }
}

fn css_shadow(s: theme::Shadow) -> String {
    let inset = if s.inset { "inset " } else { "" };
    if s.spread != 0.0 {
        format!("{inset}{}px {}px {}px {}px {}", s.x, s.y, s.blur, s.spread, css_color(s.color))
    } else {
        format!("{inset}{}px {}px {}px {}", s.x, s.y, s.blur, css_color(s.color))
    }
}

fn css_shadows(layers: &[theme::Shadow], light: bool, accent: &theme::AccentPalette) -> String {
    layers
        .iter()
        .map(|&s| css_shadow(theme::resolve_shadow_with(s, light, accent)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Emit `:root:root:root { ... }` CSS variables for the core's active theme (dark/light) and accent colour.
pub fn theme_css(core: &Core) -> String {
    let light = core.is_light_theme();
    let accent = core.accent_palette();
    let c = |token: u32| css_color(theme::resolve_color_with(token, light, &accent));

    let mut out = String::with_capacity(2048);
    // Triple `:root` outranks the site stylesheet's `:root[data-theme="light"]` on the /b/ page.
    out.push_str(":root:root:root {\n");
    let _ = writeln!(out, "  color-scheme: {};", if light { "light" } else { "dark" });

    // Surfaces
    let _ = writeln!(out, "  --graphite-void: {};", c(theme::GRAPHITE_VOID));
    let _ = writeln!(out, "  --graphite-grid: {};", c(theme::GRAPHITE_GRID));
    let _ = writeln!(out, "  --island-bg: {};", c(theme::ISLAND_BG));
    let _ = writeln!(out, "  --island-quiet-bg: {};", c(theme::ISLAND_QUIET_BG));
    let _ = writeln!(out, "  --island-quiet-line: {};", c(theme::ISLAND_QUIET_LINE));
    let _ = writeln!(out, "  --island-solid: {};", c(theme::ISLAND_SOLID));
    let _ = writeln!(out, "  --island-solid-float: {};", c(theme::ISLAND_SOLID_FLOAT));
    let _ = writeln!(out, "  --island-raised: {};", c(theme::ISLAND_RAISED));
    let _ = writeln!(out, "  --island-hover: {};", c(theme::ISLAND_HOVER));
    let _ = writeln!(out, "  --menu-bg: {};", c(theme::MENU_BG));
    let _ = writeln!(out, "  --well-bg: {};", c(theme::WELL_BG));
    let _ = writeln!(out, "  --scrim: {};", c(theme::SCRIM));

    // Borders & shadows
    let _ = writeln!(out, "  --line: {};", c(theme::LINE));
    let _ = writeln!(out, "  --line-strong: {};", c(theme::LINE_STRONG));
    let _ = writeln!(out, "  --line-soft: {};", c(theme::LINE_SOFT));
    let _ = writeln!(out, "  --spec-top: {};", css_shadows(&[theme::SPEC_TOP], light, &accent));
    let _ = writeln!(out, "  --shadow-island: {};", css_shadows(&theme::SHADOW_ISLAND, light, &accent));
    let _ = writeln!(out, "  --shadow-dialog: {};", css_shadows(&theme::SHADOW_DIALOG, light, &accent));
    let _ = writeln!(out, "  --shadow-popover: {};", css_shadows(&theme::SHADOW_POPOVER, light, &accent));

    // Inks
    let _ = writeln!(out, "  --ink-strong: {};", c(theme::INK_STRONG));
    let _ = writeln!(out, "  --ink: {};", c(theme::INK));
    let _ = writeln!(out, "  --muted: {};", c(theme::MUTED));
    let _ = writeln!(out, "  --subtle: {};", c(theme::SUBTLE));
    let _ = writeln!(out, "  --avatar-ink: {};", css_color(theme::AVATAR_INK));

    // Accent + legacy gold aliases
    let _ = writeln!(out, "  --accent: {};", c(theme::ACCENT));
    let _ = writeln!(out, "  --accent-hover: {};", c(theme::ACCENT_HOVER));
    let _ = writeln!(out, "  --accent-soft: {};", c(theme::ACCENT_SOFT));
    let _ = writeln!(out, "  --accent-soft-hover: {};", c(theme::ACCENT_SOFT_HOVER));
    let _ = writeln!(out, "  --accent-border: {};", c(theme::ACCENT_BORDER));
    let _ = writeln!(out, "  --accent-ink: {};", c(theme::ACCENT_INK));
    let _ = writeln!(out, "  --accent-focus-ring: {};", c(theme::ACCENT_FOCUS_RING));
    let _ = writeln!(out, "  --accent-white-bg: {};", css_color(theme::LIGHT_ACCENT));
    let _ = writeln!(out, "  --accent-white-hover-bg: {};", css_color(theme::LIGHT_ACCENT_HOVER));
    out.push_str("  --gold: var(--accent);\n");
    out.push_str("  --gold-hover: var(--accent-hover);\n");
    out.push_str("  --gold-soft: var(--accent-soft);\n");
    out.push_str("  --gold-border: var(--accent-border);\n");
    out.push_str("  --gold-ink: var(--accent-ink);\n");

    // Semantic pigments
    let _ = writeln!(out, "  --live: {};", c(theme::LIVE));
    let _ = writeln!(out, "  --live-soft: {};", c(theme::LIVE_SOFT));
    let _ = writeln!(out, "  --live-border: {};", c(theme::LIVE_BORDER));
    let _ = writeln!(out, "  --warn: {};", c(theme::WARN));
    let _ = writeln!(out, "  --warn-soft: {};", c(theme::WARN_SOFT));
    let _ = writeln!(out, "  --warn-border: {};", c(theme::WARN_BORDER));
    let _ = writeln!(out, "  --danger: {};", c(theme::DANGER));
    let _ = writeln!(out, "  --danger-bg: {};", c(theme::DANGER_BG));
    let _ = writeln!(out, "  --danger-border: {};", c(theme::DANGER_BORDER));

    // Peers & controls
    for (idx, &peer) in theme::PEER_COLORS.iter().enumerate() {
        let _ = writeln!(out, "  --peer-{idx}: {};", css_color(peer));
    }
    let _ = writeln!(out, "  --presence-offline: {};", c(theme::PRESENCE_OFFLINE));
    let _ = writeln!(out, "  --presence-ring: {};", c(theme::PRESENCE_RING));
    let _ = writeln!(out, "  --slider-track-bg: {};", c(theme::SLIDER_TRACK_BG));
    let _ = writeln!(out, "  --kbd-box-bg: {};", c(theme::KBD_BOX_BG));
    let _ = writeln!(out, "  --swatch-border: {};", c(theme::SWATCH_BORDER));

    // Typography
    let _ = writeln!(out, "  --font-sans: {};", theme::FONT_SANS_STACK);
    let _ = writeln!(out, "  --font-mono: {};", theme::FONT_MONO_STACK);
    let _ = writeln!(out, "  --text-xs: {}px;", theme::TEXT_XS);
    let _ = writeln!(out, "  --text-sm: {}px;", theme::TEXT_SM);
    let _ = writeln!(out, "  --text-base: {}px;", theme::TEXT_BASE);
    let _ = writeln!(out, "  --text-md: {}px;", theme::TEXT_MD);
    let _ = writeln!(out, "  --text-lg: {}px;", theme::TEXT_LG);

    // Control heights & radii
    let _ = writeln!(out, "  --ctl-h: {}px;", theme::CTL_H);
    let _ = writeln!(out, "  --ctl-sm: {}px;", theme::CTL_SM);
    let _ = writeln!(out, "  --r-xs: {}px;", theme::R_XS);
    let _ = writeln!(out, "  --r-sm: {}px;", theme::R_SM);
    let _ = writeln!(out, "  --r-md: {}px;", theme::R_MD);
    let _ = writeln!(out, "  --r-lg: {}px;", theme::R_LG);
    let _ = writeln!(out, "  --r-pill: {}px;", theme::R_PILL);
    // The 17 application colour roles of the active preset (`#122`).
    for (role, hex) in theme::roles_for(core, theme::current_preset(core)).iter() {
        let _ = writeln!(out, "  --role-{}: {hex};", role_css_name(role));
    }
    out.push_str("}\n");
    out
}

/// `canvasBackground` -> `canvas-background`.
fn role_css_name(role: &str) -> String {
    let mut out = String::with_capacity(role.len() + 2);
    for ch in role.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NullStore;
    impl ref_core::Store for NullStore {
        fn read(&self, _name: &str) -> Option<Vec<u8>> { None }
        fn write(&self, _name: &str, _bytes: &[u8]) -> std::io::Result<()> { Ok(()) }
    }

    #[test]
    fn emits_core_theme_variables() {
        let core = Core::new(Box::new(NullStore), 1);
        let css = theme_css(&core);
        assert!(css.starts_with(":root:root:root {"));
        assert!(css.contains("--graphite-void: #171513;"));
        assert!(css.contains("--accent: #7c9cff;"));
        assert!(css.contains("--peer-0: #c8b698;"));
        assert!(css.contains("--ctl-h: 30px;"));
    }

    #[test]
    fn emits_all_17_role_variables_for_the_active_preset() {
        let mut core = Core::new(Box::new(NullStore), 1);
        let css = theme_css(&core);
        assert_eq!(css.matches("  --role-").count(), 17);
        assert!(css.contains("--role-canvas-background: #171513;"));
        assert!(css.contains("--role-menu-border:"));
        theme::apply_preset(&mut core, ref_core::action::ThemePreset::Glass);
        let css = theme_css(&core);
        assert!(css.contains("--role-primary: #8fb8ff;"), "{css}");
    }
}
