//! Значки из assets/icons (Tabler Icons, MIT): build.rs переводит SVG в контуры сетки 24x24.

use tiny_skia::{Path, PathBuilder};

include!(concat!(env!("OUT_DIR"), "/icons.rs"));

pub fn path(name: &str) -> Option<Path> {
    let (_, data) = ICONS.iter().find(|(n, _)| *n == name)?;
    let mut b = PathBuilder::new();
    let mut i = 0;
    while i < data.len() {
        let p = &data[i + 1..];
        i += 1 + match data[i] as u8 {
            0 => {
                b.move_to(p[0], p[1]);
                2
            }
            1 => {
                b.line_to(p[0], p[1]);
                2
            }
            2 => {
                b.quad_to(p[0], p[1], p[2], p[3]);
                4
            }
            3 => {
                b.cubic_to(p[0], p[1], p[2], p[3], p[4], p[5]);
                6
            }
            _ => {
                b.close();
                0
            }
        };
    }
    b.finish()
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_icon_is_a_shape_inside_its_grid() {
        assert!(super::ICONS.len() >= 25);
        for (name, _) in super::ICONS {
            let b = super::path(name).unwrap_or_else(|| panic!("{name}")).bounds();
            assert!(b.left() >= 0.0 && b.top() >= 0.0 && b.right() <= 24.0 && b.bottom() <= 24.0 && b.width() > 6.0, "{name} {b:?}");
        }
    }
}
