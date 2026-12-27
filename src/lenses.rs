// SPDX-FileCopyrightText: 2026 The Atoll authors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which one of several lenses is for which zoom.

/// How near a zoom has to be to a lens to mean it, so that nobody changes the lens by accident.
const SNAP: f64 = 0.05;

/// Goes to a lens that is almost meant. `lenses` are the zoom factors of the lenses.
pub fn snap(lenses: &[f64], zoom: f64) -> f64 {
    if lenses.len() < 2 {
        return zoom;
    }
    lenses
        .iter()
        .copied()
        .find(|lens| (zoom / lens - 1.0).abs() < SNAP)
        .unwrap_or(zoom)
}

/// The lens for `zoom`: the closest one that still has all of the picture.
///
/// Changing the lens stops the preview for a moment. So while the fingers are still moving, not
/// `settled`, a lens stays as long as it can show what is asked for. `lenses` are in ascending
/// order and `current` is an index of them.
pub fn choose(lenses: &[f64], current: usize, zoom: f64, settled: bool) -> usize {
    let best = lenses.iter().rposition(|lens| *lens <= zoom).unwrap_or(0);
    if settled || (best < current && zoom < lenses[current] * (1.0 - SNAP)) {
        best
    } else {
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LENSES: [f64; 2] = [0.6, 1.0];

    #[test]
    fn test_snap() {
        assert_eq!(snap(&LENSES, 0.97), 1.0);
        assert_eq!(snap(&LENSES, 1.03), 1.0);
        assert_eq!(snap(&LENSES, 0.62), 0.6);
        assert_eq!(snap(&LENSES, 0.8), 0.8);
        // A single camera goes where the fingers are
        assert_eq!(snap(&[1.0], 1.03), 1.03);
    }

    #[test]
    fn test_choose_settled() {
        assert_eq!(choose(&LENSES, 1, 0.6, true), 0);
        assert_eq!(choose(&LENSES, 1, 0.9, true), 0);
        assert_eq!(choose(&LENSES, 0, 1.0, true), 1);
        assert_eq!(choose(&LENSES, 0, 3.0, true), 1);
        assert_eq!(choose(&LENSES, 0, 0.1, true), 0);
        assert_eq!(choose(&[1.0], 0, 4.0, true), 0);
    }

    #[test]
    fn test_choose_moving() {
        // The wide lens can show everything closer, too
        assert_eq!(choose(&LENSES, 0, 2.0, false), 0);
        // The main lens can't show more than it has
        assert_eq!(choose(&LENSES, 1, 0.9, false), 0);
        assert_eq!(choose(&LENSES, 1, 0.98, false), 1);
    }
}
