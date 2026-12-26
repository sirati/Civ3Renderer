//! The art of C3X's districts as the render description needs it: every
//! slice of an image C3X draws on the map (`crate::districts`), a sprite
//! anchored where C3X puts it relative to the tile's cell, described as
//! districts appear (like unit art).

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// A slice of an image drawn on a tile: `size` pixels from `origin` in the
/// image, its top-left `offset` from the tile's 128×64 cell origin.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slice {
    /// Relative to the art roots, as C3X loads it.
    pub image: String,
    pub origin: (u32, u32),
    pub size: (u32, u32),
    pub offset: (i32, i32),
}

impl Slice {
    pub fn of(d: &crate::districts::DistrictDraw) -> Slice {
        Slice { image: d.image.clone(), origin: d.origin, size: d.size, offset: d.offset }
    }
}

/// The slices of every district on the map, as either zoom draws them: the
/// zoomed-out view draws the same sprites at half size, from their offset
/// as it is (C3X does not scale what it adds to the drawing position); only
/// where it puts resources differs. So zooming out needs no new art.
pub fn slices(world: &crate::world::Civ3World) -> Vec<Slice> {
    let mut out = Vec::new();
    for d in &world.districts {
        for zoomed_out in [false, true] {
            let stages = crate::districts::stages(world, d.x, d.y, zoomed_out);
            out.extend(stages.buildings.iter().chain(&stages.resources).map(Slice::of));
        }
    }
    out
}

/// Layers district slices go into, in drawing order (a tile shows at most
/// this many slices: e.g. a great wall's pillar and segments).
pub const LAYERS: [&str; 6] = ["district_0", "district_1", "district_2", "district_3", "district_4", "district_5"];
/// Resource sprites drawn before a district that covers them.
pub const UNDER_RESOURCE_LAYERS: [&str; 3] = ["district_under_resource_0", "district_under_resource_1", "district_under_resource_2"];
/// Resources drawn after the district, in the original resource pass.
pub const RESOURCE_LAYERS: [&str; 3] = ["district_resource_0", "district_resource_1", "district_resource_2"];

impl Slice {
    /// Its sprite set's name.
    pub fn sprite(&self) -> String {
        let ((x, y), (w, h), (dx, dy)) = (self.origin, self.size, self.offset);
        format!("District@{}#{x},{y},{w},{h}@{dx},{dy}/0", self.image)
    }
}

/// The slices described so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DistrictArt {
    slices: BTreeSet<Slice>,
}

fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl DistrictArt {
    /// How many slices are described.
    pub fn len(&self) -> usize {
        self.slices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slices.is_empty()
    }

    /// Adds `slices`; whether any was new.
    pub fn add<'a>(&mut self, slices: impl IntoIterator<Item = &'a Slice>) -> bool {
        let mut new = false;
        for s in slices {
            if s.size.0 > 0 && s.size.1 > 0 && !self.slices.contains(s) {
                self.slices.insert(s.clone());
                new = true;
            }
        }
        new
    }

    /// The slices this has that `other` does not.
    pub fn minus(&self, other: &DistrictArt) -> DistrictArt {
        DistrictArt { slices: self.slices.difference(&other.slices).cloned().collect() }
    }

    /// Render description entries: an image per file, a sheet per slice.
    pub fn description(&self) -> String {
        let mut out = String::from("\n# District art (generated).\n");
        let images: BTreeSet<&str> = self.slices.iter().map(|s| s.image.as_str()).collect();
        let index = |image: &str| images.iter().position(|i| *i == image).unwrap_or(0);
        for (n, image) in images.iter().enumerate() {
            let _ = writeln!(out, "[images.district_image_{n}]\nsource = {}\n", toml_str(image));
        }
        for (n, s) in self.slices.iter().enumerate() {
            let ((x, y), (w, h), (dx, dy)) = (s.origin, s.size, s.offset);
            // (C3X cuts these with the game's own sprite slicing, so they are
            // stored cropped to their boxes like the game's own art, and a
            // zoomed-out view samples them from there, keeping their offset.)
            let _ = writeln!(
                out,
                "[sheets.district_{n}]\nimage = \"district_image_{}\"\norigin = [{x}, {y}]\ncell = [{w}, {h}]\ngrid = [1, 1]\nanchor = [{dx}, {dy}]\ngroup = {}\nsample_from = \"box\"\nscaling = \"scale_keep_anchor\"\n",
                index(&s.image),
                toml_str(s.sprite().trim_end_matches("/0")),
            );
        }
        out
    }

    /// Populates `out` directly with the same district image and sheet entries
    /// as [`Self::description`].
    pub fn addition_into(&self, out: &mut render_desc::Addition) {
        let images: BTreeSet<&str> = self.slices.iter().map(|s| s.image.as_str()).collect();
        let index: std::collections::HashMap<&str, usize> =
            images.iter().enumerate().map(|(i, img)| (*img, i)).collect();
        for (n, image) in images.iter().enumerate() {
            out.images.insert(
                format!("district_image_{n}"),
                render_desc::ImageDesc {
                    source: (*image).to_owned(),
                    options: toml::Table::new(),
                },
            );
        }
        for (n, s) in self.slices.iter().enumerate() {
            let ((x, y), (w, h), (dx, dy)) = (s.origin, s.size, s.offset);
            out.sheets.insert(
                format!("district_{n}"),
                render_desc::SheetDesc {
                    image: format!("district_image_{}", index[s.image.as_str()]),
                    origin: [x, y],
                    cell: [w, h],
                    grid: Some([1, 1]),
                    anchor: [dx, dy],
                    group: Some(s.sprite().trim_end_matches("/0").to_owned()),
                    sample_from: render_desc::SampleFrom::Box,
                    scaling: render_desc::SheetScaling::ScaleKeepAnchor,
                    ..Default::default()
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_are_described_once() {
        let s = Slice { image: "Art/Districts/Summer/1200/Bridge.PCX".into(), origin: (176, 112), size: (176, 112), offset: (-24, -48) };
        let mut art = DistrictArt::default();
        assert!(art.add([&s]));
        assert!(!art.add([&s]));
        let d = art.description();
        assert!(d.contains("origin = [176, 112]\ncell = [176, 112]\ngrid = [1, 1]\nanchor = [-24, -48]"));
        // Cut by the game's slicing: sampled from the box when zoomed out,
        // from its offset as it is.
        assert!(d.contains("sample_from = \"box\"\nscaling = \"scale_keep_anchor\""));
        assert!(d.contains(&format!("group = \"{}\"", s.sprite().trim_end_matches("/0"))));
    }
}
