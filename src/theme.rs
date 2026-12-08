//! Reads the current Omarchy theme so the popup uses the same colors as the
//! shell's menus ([menu] in shell.toml, falling back to colors.toml).

use std::path::PathBuf;

fn theme_dir() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    state.join("omarchy/current/theme")
}

fn read_table(name: &str) -> toml::Table {
    std::fs::read_to_string(theme_dir().join(name))
        .ok()
        .and_then(|s| s.parse::<toml::Table>().ok())
        .unwrap_or_default()
}

/// "#rrggbb" plus an alpha 0..1 → "rgba(r,g,b,a)"; anything unparseable gives the fallback.
fn rgba(hex: Option<&str>, alpha: f64, fallback: &str) -> String {
    let h = hex.unwrap_or(fallback).trim_start_matches('#');
    let h = if h.len() >= 6 && h[..6].chars().all(|c| c.is_ascii_hexdigit()) { h } else { fallback.trim_start_matches('#') };
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0);
    format!("rgba({},{},{},{:.3})", c(0), c(2), c(4), alpha.clamp(0.0, 1.0))
}

pub fn css() -> String {
    let colors = read_table("colors.toml");
    let shell = read_table("shell.toml");
    let menu = shell.get("menu").and_then(|v| v.as_table()).cloned().unwrap_or_default();

    let col = |k: &str| colors.get(k).and_then(|v| v.as_str());
    let fg = col("foreground").unwrap_or("#d8dee9");
    let bg = col("background").unwrap_or("#2e3440");
    let accent = col("accent").unwrap_or("#81a1c1");

    // Menu values can be a color or a reference such as "hyprland.active-border-foreground".
    let m = |k: &str| menu.get(k).and_then(|v| v.as_str()).filter(|s| s.starts_with('#'));
    let a = |k: &str, d: f64| menu.get(k).and_then(|v| v.as_float().or(v.as_integer().map(|i| i as f64))).unwrap_or(d);

    let card = rgba(m("background").or(Some(bg)), a("background-alpha", 1.0), bg);
    let text = rgba(m("text").or(Some(fg)), 1.0, fg);
    let dim = rgba(m("text").or(Some(fg)), 0.6, fg);
    let border = rgba(m("border").or(Some(fg)), a("border-alpha", 1.0), fg);
    let scrim = rgba(m("scrim").or(Some(bg)), a("scrim-alpha", 0.5), bg);
    let sel_bg = rgba(m("selected-background").or(Some(fg)), a("selected-background-alpha", 0.08), fg);
    let sel_text = rgba(m("selected-text").or(Some(accent)), 1.0, accent);

    format!(
        r#"
window.filesearch {{ background: {scrim}; }}
.card {{ background: {card}; border: 2px solid {border}; border-radius: 0; padding: 18px; }}
.card * {{ font-family: monospace; color: {text}; }}
entry.query {{ background: transparent; border: none; box-shadow: none; outline: none; font-size: 20px; padding: 4px 2px; min-height: 0; }}
entry.query image {{ color: {dim}; }}
list.results {{ background: transparent; }}
list.results row {{ padding: 6px 10px; border-radius: 0; background: transparent; }}
list.results row:hover {{ background: {sel_bg}; }}
list.results row:selected {{ background: {sel_bg}; }}
list.results row:selected label.name, list.results row:selected image {{ color: {sel_text}; }}
label.name {{ font-size: 15px; }}
label.dir {{ font-size: 12px; color: {dim}; }}
label.status {{ color: {dim}; font-size: 14px; padding: 18px; }}
scrolledwindow, viewport {{ background: transparent; }}
"#
    )
}
