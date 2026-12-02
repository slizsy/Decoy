//! Distance math and walking a route at a set speed.

const EARTH_R: f64 = 6_371_000.0;

pub type Pt = (f64, f64);

pub fn haversine(a: Pt, b: Pt) -> f64 {
    let (lat1, lon1) = (a.0.to_radians(), a.1.to_radians());
    let (lat2, lon2) = (b.0.to_radians(), b.1.to_radians());
    let h = ((lat2 - lat1) / 2.0).sin().powi(2)
        + lat1.cos() * lat2.cos() * ((lon2 - lon1) / 2.0).sin().powi(2);
    2.0 * EARTH_R * h.sqrt().asin()
}

/// Points (lat, lon, fraction done) one `interval` apart at `speed` m/s,
/// always ending exactly on the last waypoint. Linear interpolation is fine
/// at city scale.
pub fn walk(points: &[Pt], speed: f64, interval: f64) -> Vec<(f64, f64, f64)> {
    let mut out = vec![];
    if points.len() < 2 {
        return out;
    }
    let seg: Vec<f64> = points.windows(2).map(|w| haversine(w[0], w[1])).collect();
    let total: f64 = seg.iter().sum();
    if total <= 0.0 {
        return out;
    }
    let step = (speed * interval).max(0.01);
    let mut travelled = 0.0;
    while travelled < total {
        let mut d = travelled;
        let mut i = 0;
        while i < seg.len() && d > seg[i] {
            d -= seg[i];
            i += 1;
        }
        if i >= seg.len() {
            break;
        }
        let t = if seg[i] > 0.0 { d / seg[i] } else { 0.0 };
        let (a, b) = (points[i], points[i + 1]);
        out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, (travelled / total).min(1.0)));
        travelled += step;
    }
    let last = points[points.len() - 1];
    out.push((last.0, last.1, 1.0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haversine_known_distance() {
        // Eiffel Tower -> Notre-Dame is about 4.1 km
        let d = haversine((48.8584, 2.2945), (48.8530, 2.3499));
        assert!((4000.0..4200.0).contains(&d), "{d}");
    }

    #[test]
    fn walk_ends_on_last_point_and_is_monotonic() {
        let pts = [(45.0, -122.0), (45.001, -122.0), (45.001, -122.002)];
        let steps = walk(&pts, 13.4, 0.3);
        let last = steps.last().unwrap();
        assert_eq!((last.0, last.1, last.2), (45.001, -122.002, 1.0));
        assert!(steps.windows(2).all(|w| w[1].2 >= w[0].2));
        // ~270 m at 4.02 m/tick -> ~68 ticks
        assert!((60..80).contains(&steps.len()), "{}", steps.len());
    }

    #[test]
    fn walk_needs_two_points() {
        assert!(walk(&[(1.0, 2.0)], 1.0, 1.0).is_empty());
        assert!(walk(&[(1.0, 2.0), (1.0, 2.0)], 1.0, 1.0).is_empty());
    }
}
