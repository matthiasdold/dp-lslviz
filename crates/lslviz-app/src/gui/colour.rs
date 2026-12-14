//! Channel colouring (UI.md §3.5).
//!
//! A colour belongs to **(stream, channel)**, not to a tile: it is a pure
//! function of the channel's index (or group) and the theme, so the same
//! channel has the same colour in every tile.
//!
//! With the egui mesh renderer the colour is looked up per lane and frame
//! (a few dozen lerps). The wgpu renderer of M6 will put the same values in
//! a per-channel uniform table instead (≈ 1.6 KB), so switching the mode
//! never touches signal data.

use eframe::egui::Color32;

use super::theme::{TRACE, hex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColourMode {
    /// One calm colour; the selection stands out in the highlight colour.
    Uniform,
    /// A colormap over the channel index (electrode shafts, grids).
    Sequential,
    /// A cycled colour-blind-safe palette, for telling a few channels apart.
    Categorical,
    /// One categorical colour per channel group (type or label prefix).
    ByGroup,
}

impl ColourMode {
    pub const ALL: [ColourMode; 4] = [
        ColourMode::Uniform,
        ColourMode::Sequential,
        ColourMode::Categorical,
        ColourMode::ByGroup,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColourMode::Uniform => "Uniform",
            ColourMode::Sequential => "Sequential",
            ColourMode::Categorical => "Categorical",
            ColourMode::ByGroup => "By group",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colormap {
    Viridis,
    Cividis,
}

impl Colormap {
    pub fn label(self) -> &'static str {
        match self {
            Colormap::Viridis => "viridis",
            Colormap::Cividis => "cividis",
        }
    }

    /// 10 evenly spaced samples of the map (0 … 1), as published by
    /// matplotlib / viridisLite. Linear interpolation between them is
    /// indistinguishable from the full 256-entry table for line colours.
    fn stops(self) -> &'static [u32; 10] {
        match self {
            Colormap::Viridis => &[
                0x440154, 0x482878, 0x3E4A89, 0x31688E, 0x26828E, 0x1F9E89, 0x35B779, 0x6DCD59,
                0xB4DE2C, 0xFDE725,
            ],
            Colormap::Cividis => &[
                0x00204D, 0x00336F, 0x39486B, 0x575C6D, 0x707173, 0x8A8779, 0xA69D75, 0xC4B56C,
                0xE4CF5B, 0xFFEA46,
            ],
        }
    }

    /// The colour at `t` ∈ [0, 1].
    pub fn at(self, t: f32) -> Color32 {
        let stops = self.stops();
        let x = t.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
        let i = (x.floor() as usize).min(stops.len() - 2);
        hex(stops[i]).lerp_to_gamma(hex(stops[i + 1]), x - i as f32)
    }
}

/// Okabe & Ito (2008), the colour-blind-safe categorical palette.
/// Dark mode: as published, except black (invisible on a dark background),
/// which becomes light grey. Light mode: yellow and sky blue darkened so
/// they stay visible on white (UI.md §3.6).
const OKABE_ITO_DARK: [u32; 8] = [
    0xE69F00, 0x56B4E9, 0x009E73, 0xF0E442, 0x0072B2, 0xD55E00, 0xCC79A7, 0xBBBBBB,
];
const OKABE_ITO_LIGHT: [u32; 8] = [
    0xE69F00, 0x2E86C1, 0x009E73, 0xA68F00, 0x0072B2, 0xD55E00, 0xCC79A7, 0x000000,
];

/// The colour of channel `ch` of `n` in a stream, whose group index is
/// `group`, in `mode`.
pub fn channel_colour(
    mode: ColourMode,
    map: Colormap,
    ch: usize,
    n: usize,
    group: usize,
    dark: bool,
) -> Color32 {
    let palette = if dark {
        &OKABE_ITO_DARK
    } else {
        &OKABE_ITO_LIGHT
    };
    match mode {
        ColourMode::Uniform => TRACE.get(dark),
        ColourMode::Sequential => {
            let t = if n > 1 {
                ch as f32 / (n - 1) as f32
            } else {
                0.5
            };
            // Each background loses one end of the map: the darkest end on
            // a dark background, the bright yellow end on white.
            let t = if dark { 0.2 + 0.8 * t } else { 0.85 * t };
            map.at(t)
        }
        ColourMode::Categorical => hex(palette[ch % palette.len()]),
        ColourMode::ByGroup => hex(palette[group % palette.len()]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colormap_ends_and_middle() {
        assert_eq!(Colormap::Viridis.at(0.0), hex(0x440154));
        assert_eq!(Colormap::Viridis.at(1.0), hex(0xFDE725));
        assert_eq!(Colormap::Cividis.at(2.0), hex(0xFFEA46), "clamped");
        // Exactly on a stop.
        assert_eq!(Colormap::Viridis.at(1.0 / 9.0), hex(0x482878));
    }

    #[test]
    fn sequential_drops_one_end_per_theme() {
        let first_dark = channel_colour(ColourMode::Sequential, Colormap::Viridis, 0, 10, 0, true);
        assert_ne!(
            first_dark,
            hex(0x440154),
            "darkest end dropped in dark mode"
        );
        let last_light = channel_colour(ColourMode::Sequential, Colormap::Viridis, 9, 10, 0, false);
        assert_ne!(
            last_light,
            hex(0xFDE725),
            "yellow end dropped in light mode"
        );
        let last_dark = channel_colour(ColourMode::Sequential, Colormap::Viridis, 9, 10, 0, true);
        assert_eq!(last_dark, hex(0xFDE725));
    }

    #[test]
    fn categorical_cycles_and_follows_the_theme() {
        let c =
            |ch, dark| channel_colour(ColourMode::Categorical, Colormap::Viridis, ch, 20, 0, dark);
        assert_eq!(c(0, true), c(8, true), "8 colours, cycled");
        assert_ne!(c(0, true), c(1, true));
        assert_eq!(c(3, true), hex(0xF0E442));
        assert_eq!(c(3, false), hex(0xA68F00), "yellow darkened on white");
        // By group uses the group, not the channel.
        let g =
            |ch, group| channel_colour(ColourMode::ByGroup, Colormap::Viridis, ch, 20, group, true);
        assert_eq!(g(0, 2), g(17, 2));
    }
}
