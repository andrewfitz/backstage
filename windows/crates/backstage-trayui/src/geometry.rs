pub(crate) type Bounds = [i32; 4];

pub(crate) struct PreviewMap {
    bounds: Bounds,
    area: Bounds,
    scale: f64,
    left: f64,
    top: f64,
}

impl PreviewMap {
    pub(crate) fn new(area: Bounds, bounds: impl IntoIterator<Item = Bounds>) -> Option<Self> {
        if !has_area(area) {
            return None;
        }
        let bounds = bounds.into_iter().filter(|rect| has_area(*rect)).reduce(
            |[left, top, right, bottom], [x1, y1, x2, y2]| {
                [left.min(x1), top.min(y1), right.max(x2), bottom.max(y2)]
            },
        )?;
        let [map_width, map_height] = size(bounds);
        let [area_width, area_height] = size(area);
        let scale = (area_width / map_width).min(area_height / map_height);
        Some(Self {
            bounds,
            area,
            scale,
            left: f64::from(area[0]) + (area_width - map_width * scale) / 2.0,
            top: f64::from(area[1]) + (area_height - map_height * scale) / 2.0,
        })
    }

    /// Projects a window included in the map. Both axes use the same scale,
    /// and a window smaller than a raster pixel still gets a thumbnail.
    pub(crate) fn project(&self, [left, top, right, bottom]: Bounds) -> Bounds {
        let x = |coord| {
            ((f64::from(coord) - f64::from(self.bounds[0])) * self.scale + self.left).round() as i32
        };
        let y = |coord| {
            ((f64::from(coord) - f64::from(self.bounds[1])) * self.scale + self.top).round() as i32
        };
        let left = x(left).clamp(self.area[0], self.area[2] - 1);
        let top = y(top).clamp(self.area[1], self.area[3] - 1);
        [
            left,
            top,
            x(right).clamp(left + 1, self.area[2]),
            y(bottom).clamp(top + 1, self.area[3]),
        ]
    }
}

pub(crate) fn has_area([left, top, right, bottom]: Bounds) -> bool {
    right > left && bottom > top
}

fn size([left, top, right, bottom]: Bounds) -> [f64; 2] {
    [
        f64::from(right) - f64::from(left),
        f64::from(bottom) - f64::from(top),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_window_across_displays_and_beyond_their_edges() {
        let monitors = [[-1600, -900, 0, 0], [0, 0, 1600, 900]];
        let offscreen = [1550, 850, 1800, 1000];
        let windows: Vec<_> = monitors
            .iter()
            .flat_map(|[left, top, ..]| {
                (0..8).map(move |index| {
                    let x = left + index * 200;
                    [x, *top, x + 160, top + 90]
                })
            })
            .chain([offscreen])
            .collect();
        let map = PreviewMap::new(
            [17, 11, 357, 201],
            monitors.into_iter().chain(windows.iter().copied()),
        )
        .unwrap();
        let mapped: Vec<_> = windows.iter().map(|bounds| map.project(*bounds)).collect();

        assert_eq!(mapped.len(), 17);
        assert_eq!(mapped[0], [17, 11, 33, 20]);
        assert_eq!(mapped[8], [177, 101, 193, 110]);
        assert_eq!(mapped[16], [332, 186, 357, 201]);
        for bounds in &mapped[..16] {
            assert_eq!(size(*bounds), [16.0, 9.0]);
        }
    }

    #[test]
    fn centers_the_aspect_ratio_and_keeps_subpixel_windows_visible() {
        let window = [0, 0, 1600, 900];
        let map = PreviewMap::new([10, 20, 170, 220], [window]).unwrap();
        assert_eq!(map.project(window), [10, 75, 170, 165]);

        let small = [i32::MAX - 1, i32::MAX - 1, i32::MAX, i32::MAX];
        let map = PreviewMap::new([10, 20, 13, 22], [[i32::MIN, i32::MIN, 0, 0], small]).unwrap();
        assert_eq!(map.project(small), [12, 21, 13, 22]);
    }
}
