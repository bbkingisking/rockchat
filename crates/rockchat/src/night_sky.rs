//! The login screen's background: a night sky. Stars drift slowly and
//! twinkle, and now and then a light arcs from one star to a neighbour.
//! With reduce motion on, the sky holds still and no arcs come.
//!
//! Its preview, with sliders for the numbers below, is
//! `sandbox/night-sky/index.html` (not committed); the logic there matches
//! this file, down to the random numbers.
//!
//! Only what GPUI paints cheaply is used: round quads for stars (a halo is two
//! faint, wider ones, as there's no blur), stroked paths for arcs, and a
//! two-stop gradient behind them.

use std::cell::Cell;
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::*;

/// The stars sit on one tile this size, in pixels, repeated if the window is
/// bigger: they don't stretch with the window, and resizing doesn't move them.
const TILE_W: f32 = 2048.;
const TILE_H: f32 = 1536.;
/// One star per this many square pixels.
const AREA_PER_STAR: f32 = 1850.;
/// How fast the nearest stars drift, in pixels a second; farther ones slower.
/// The way they drift: down and to the left, as the sky turns.
const DRIFT_SPEED: f32 = 8.;
const DRIFT_DIR: (f32, f32) = (-0.94, 0.34);
/// Seconds between arcs: at least `ARC_GAP_MIN`, plus a random wait
/// (exponential, so arcs never come on a beat), `ARC_EVERY` on average.
const ARC_EVERY: f32 = 2.;
const ARC_GAP_MIN: f32 = 1.;
/// Scales each star's twinkle: 1 is gentle, 2 lets some fade almost out.
const TWINKLE: f32 = 2.;
/// How long one arc takes, from leaving to the tail arriving.
const ARC_SECONDS: f32 = 1.6;
/// Arc ends: this far apart, in pixels, and one of the start's nearest 3.
const ARC_MIN_LENGTH: f32 = 30.;
const ARC_MAX_LENGTH: f32 = 160.;
const ARC_NEIGHBOURS: usize = 3;
/// How far arcs stay from the login form, in pixels.
const FORM_MARGIN: f32 = 24.;
const ARC_COLOR: u32 = 0x9fd4ff;
/// The sky, top to bottom.
const SKY_TOP: u32 = 0x05081a;
const SKY_BOTTOM: u32 = 0x141c38;
const SEED: u32 = 7;

/// Star colours and how often each comes: mostly white, some blue, a few warm.
const TINTS: [(u32, f32); 4] = [
    (0xffffff, 6.),
    (0xc8dcff, 3.),
    (0xffeccd, 1.2),
    (0xffcdb4, 0.4),
];

/// A small, seedable random number generator (SplitMix32): the preview uses
/// the same one, so a seed gives the same sky in both.
struct Rng(u32);

impl Rng {
    /// A number in 0..1.
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9);
        let mut z = self.0;
        z = (z ^ (z >> 16)).wrapping_mul(0x85eb_ca6b);
        z = (z ^ (z >> 13)).wrapping_mul(0xc2b2_ae35);
        ((z ^ (z >> 16)) as f64 / 4_294_967_296.) as f32
    }
}

struct Star {
    /// Where on the tile it starts.
    x: f32,
    y: f32,
    radius: f32,
    /// Its alpha, before twinkling.
    brightness: f32,
    /// 0.3 (far, slow) to 1 (near, the full drift speed).
    depth: f32,
    /// Radians a second, how much of its brightness it loses at the dimmest,
    /// and where in the cycle it starts.
    twinkle_speed: f32,
    twinkle_amount: f32,
    phase: f32,
    tint: Hsla,
}

fn make_stars(seed: u32) -> Vec<Star> {
    let mut rng = Rng(seed);
    let count = (TILE_W * TILE_H / AREA_PER_STAR).round() as usize;
    let total_weight: f32 = TINTS.iter().map(|(_, weight)| weight).sum();
    (0..count)
        .map(|_| {
            let mut pick = rng.next() * total_weight;
            let mut tint = TINTS[0].0;
            for (color, weight) in TINTS {
                pick -= weight;
                if pick < 0. {
                    tint = color;
                    break;
                }
            }
            // Cubed: most stars tiny, a few large.
            let big = rng.next();
            Star {
                x: rng.next() * TILE_W,
                y: rng.next() * TILE_H,
                radius: 0.45 + 1.35 * big * big * big,
                brightness: 0.35 + 0.65 * rng.next(),
                depth: 0.3 + 0.7 * rng.next(),
                twinkle_speed: 0.4 + 1.6 * rng.next(),
                twinkle_amount: 0.08 + 0.35 * rng.next() * rng.next(),
                phase: rng.next() * TAU,
                tint: rgb(tint).into(),
            }
        })
        .collect()
}

impl Star {
    /// Where it is at `t` seconds, on a sky `w` × `h`. The tile wraps, and
    /// its middle is the sky's middle, behind the form.
    fn at(&self, t: f32, w: f32, h: f32) -> (f32, f32) {
        let drift = DRIFT_SPEED * self.depth * t;
        let x = (self.x + DRIFT_DIR.0 * drift).rem_euclid(TILE_W);
        let y = (self.y + DRIFT_DIR.1 * drift).rem_euclid(TILE_H);
        (x + (w - TILE_W) / 2., y + (h - TILE_H) / 2.)
    }

    fn alpha(&self, t: f32) -> f32 {
        let wave = (t * self.twinkle_speed + self.phase).sin();
        (self.brightness * (1. - TWINKLE * self.twinkle_amount * (0.5 - 0.5 * wave))).clamp(0., 1.)
    }
}

/// A light travelling from star `a` to star `b` along a bow.
struct Arc {
    a: usize,
    b: usize,
    start: f32,
    /// How far the bow bends, as a share of its length; the sign says which side.
    bow: f32,
}

impl Arc {
    /// The bow's control point, between ends `a` and `b`.
    fn control(&self, a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
        let middle = ((a.0 + b.0) / 2., (a.1 + b.1) / 2.);
        // At right angles to the line, scaled by its length.
        (
            middle.0 - (b.1 - a.1) * self.bow,
            middle.1 + (b.0 - a.0) * self.bow,
        )
    }
}

/// A rectangle, in the sky's pixels.
#[derive(Clone, Copy, Debug)]
struct Rect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Rect {
    fn contains(&self, (x, y): (f32, f32)) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
}

/// Picks two neighbouring stars to join: a bright one on screen, then one of
/// its nearest on-screen neighbours, with no part of the bow over `avoid`
/// (the form). `None` if no pair fits.
fn pick_pair(
    stars: &[Star],
    t: f32,
    w: f32,
    h: f32,
    avoid: Option<Rect>,
    bow: f32,
    rng: &mut Rng,
) -> Option<(usize, usize)> {
    let edge = 20.;
    let visible = |p: (f32, f32)| {
        p.0 > edge
            && p.1 > edge
            && p.0 < w - edge
            && p.1 < h - edge
            && !avoid.is_some_and(|r| r.contains(p))
    };
    let on_screen: Vec<(usize, (f32, f32))> = stars
        .iter()
        .enumerate()
        .map(|(i, star)| (i, star.at(t, w, h)))
        .filter(|&(_, p)| visible(p))
        .collect();
    let bright: Vec<_> = on_screen
        .iter()
        .filter(|(i, _)| stars[*i].brightness > 0.6)
        .collect();
    if bright.is_empty() {
        return None;
    }
    for _ in 0..10 {
        let &&(a, pa) = &bright[(rng.next() * bright.len() as f32) as usize % bright.len()];
        let mut near: Vec<(usize, f32)> = on_screen
            .iter()
            .filter(|(b, _)| *b != a)
            .map(|&(b, pb)| (b, (pb.0 - pa.0).hypot(pb.1 - pa.1)))
            .filter(|&(_, d)| (ARC_MIN_LENGTH..ARC_MAX_LENGTH).contains(&d))
            .collect();
        near.sort_by(|x, y| x.1.total_cmp(&y.1));
        near.truncate(ARC_NEIGHBOURS);
        // Nearest first; skip any whose bow would cross the form.
        let start = (rng.next() * near.len() as f32) as usize;
        for k in 0..near.len() {
            let (b, _) = near[(start + k) % near.len()];
            let pb = stars[b].at(t, w, h);
            let arc = Arc {
                a,
                b,
                start: t,
                bow,
            };
            let c = arc.control(pa, pb);
            let clear = (0..=8).all(|i| visible(quad_at(pa, c, pb, i as f32 / 8.)));
            if clear {
                return Some((a, b));
            }
        }
    }
    None
}

/// A point on the quadratic curve from `p0` via `c` to `p1`.
fn quad_at(p0: (f32, f32), c: (f32, f32), p1: (f32, f32), u: f32) -> (f32, f32) {
    let v = 1. - u;
    (
        v * v * p0.0 + 2. * v * u * c.0 + u * u * p1.0,
        v * v * p0.1 + 2. * v * u * c.1 + u * u * p1.1,
    )
}

/// The control point of the piece of that curve from `u0` to `u1` (its
/// "blossom"): the piece is itself a quadratic curve.
fn quad_control(p0: (f32, f32), c: (f32, f32), p1: (f32, f32), u0: f32, u1: f32) -> (f32, f32) {
    let w0 = (1. - u0) * (1. - u1);
    let wc = (1. - u0) * u1 + u0 * (1. - u1);
    let w1 = u0 * u1;
    (
        w0 * p0.0 + wc * c.0 + w1 * p1.0,
        w0 * p0.1 + wc * c.1 + w1 * p1.1,
    )
}

fn ease(u: f32) -> f32 {
    if u < 0.5 {
        2. * u * u
    } else {
        1. - (-2. * u + 2.).powi(2) / 2.
    }
}

/// What one frame paints, worked out in `render` and handed to the canvas.
struct Frame {
    stars: Vec<StarDot>,
    strokes: Vec<Stroke>,
    /// The travelling lights at the arcs' heads.
    heads: Vec<(f32, f32)>,
}

/// A star as painted this frame.
struct StarDot {
    centre: (f32, f32),
    radius: f32,
    alpha: f32,
    tint: Hsla,
    /// How much it flares as an arc leaves or lands (0..1).
    flare: f32,
}

/// A piece of an arc: a quadratic curve, and how bright it is (0..1).
struct Stroke {
    from: (f32, f32),
    control: (f32, f32),
    to: (f32, f32),
    fade: f32,
}

/// Where the login form is, in window pixels, for arcs to keep clear of. The
/// form's `tracker` writes it as the form is laid out; the sky reads it.
#[derive(Clone, Default)]
pub struct FormBounds(Rc<Cell<Option<Bounds<Pixels>>>>);

impl FormBounds {
    /// Put inside the form's box (which must be `relative`): an empty element
    /// covering it that notes where it is.
    pub fn tracker(&self) -> impl IntoElement {
        let cell = self.0.clone();
        canvas(move |bounds, _, _| cell.set(Some(bounds)), |_, _, _, _| {})
            .absolute()
            .size_full()
    }

    fn rect(&self) -> Option<Rect> {
        self.0.get().map(|b| Rect {
            left: f32::from(b.left()) - FORM_MARGIN,
            top: f32::from(b.top()) - FORM_MARGIN,
            right: f32::from(b.right()) + FORM_MARGIN,
            bottom: f32::from(b.bottom()) + FORM_MARGIN,
        })
    }
}

pub struct NightSky {
    stars: Vec<Star>,
    arcs: Vec<Arc>,
    rng: Rng,
    /// The sky's own time, in seconds: it only runs while the sky moves, so
    /// stopping and starting again (reduce motion, logging in and out) picks
    /// up where it left off instead of jumping.
    clock: f32,
    last_frame: Option<Instant>,
    next_arc_at: f32,
    form: FormBounds,
}

impl NightSky {
    pub fn new(form: FormBounds) -> Self {
        let stars = make_stars(SEED);
        log::debug!("night sky: {} stars", stars.len());
        Self {
            stars,
            arcs: Vec::new(),
            rng: Rng(SEED ^ 0xa5a5),
            clock: 0.,
            last_frame: None,
            next_arc_at: 1.5,
            form,
        }
    }

    /// Moves the clock on, if the sky is moving.
    fn tick(&mut self, moving: bool) {
        if !moving {
            if self.last_frame.take().is_some() {
                log::debug!("night sky: holding still");
            }
            self.arcs.clear();
            return;
        }
        let now = Instant::now();
        match self.last_frame {
            // At most a tenth of a second a frame: after a pause (the window
            // hidden, or the sky not shown), it carries on rather than leaps.
            Some(last) => self.clock += (now - last).as_secs_f32().min(0.1),
            None => log::debug!("night sky: moving"),
        }
        self.last_frame = Some(now);
    }

    /// Ends finished arcs, and starts one if it's time.
    fn update_arcs(&mut self, w: f32, h: f32) {
        let t = self.clock;
        self.arcs.retain(|arc| t - arc.start < ARC_SECONDS);
        if t < self.next_arc_at {
            return;
        }
        let bow = if self.rng.next() < 0.5 { -1. } else { 1. } * (0.15 + 0.2 * self.rng.next());
        let avoid = self.form.rect();
        match pick_pair(&self.stars, t, w, h, avoid, bow, &mut self.rng) {
            Some((a, b)) => {
                log::debug!("night sky: an arc from star {a} to star {b}");
                self.arcs.push(Arc {
                    a,
                    b,
                    start: t,
                    bow,
                });
            }
            None => log::debug!("night sky: no stars to arc between"),
        }
        let wait = -(1. - self.rng.next()).ln() * (ARC_EVERY - ARC_GAP_MIN);
        self.next_arc_at = t + ARC_GAP_MIN + wait;
    }

    fn frame(&self, w: f32, h: f32) -> Frame {
        let t = self.clock;
        let mut flare = vec![0f32; self.stars.len()];
        let mut strokes = Vec::new();
        let mut heads = Vec::new();

        for arc in &self.arcs {
            let a = self.stars[arc.a].at(t, w, h);
            let b = self.stars[arc.b].at(t, w, h);
            let c = arc.control(a, b);
            let age = ((t - arc.start) / ARC_SECONDS).clamp(0., 1.);
            // The head arrives at three quarters of the time; the tail
            // follows it in. Between them, pieces a little brighter toward
            // the head (a stroke has one colour, so the fade is in steps).
            let head = ease((age / 0.75).min(1.));
            let tail = ease(((age - 0.2) / 0.8).max(0.));
            const STEPS: usize = 14;
            for i in 0..STEPS {
                let u0 = tail + (head - tail) * i as f32 / STEPS as f32;
                let u1 = tail + (head - tail) * (i + 1) as f32 / STEPS as f32;
                strokes.push(Stroke {
                    from: quad_at(a, c, b, u0),
                    control: quad_control(a, c, b, u0, u1),
                    to: quad_at(a, c, b, u1),
                    fade: (i + 1) as f32 / STEPS as f32,
                });
            }
            if head < 1. {
                heads.push(quad_at(a, c, b, head));
            }
            // The start flares as the light leaves, the end as it lands.
            let leaving = (1. - age * 4.).max(0.) * 0.6;
            let landing = if age > 0.7 {
                (1. - (age - 0.7) / 0.3).max(0.)
            } else {
                0.
            };
            flare[arc.a] = flare[arc.a].max(leaving);
            flare[arc.b] = flare[arc.b].max(landing);
        }

        let mut stars = Vec::new();
        for (i, star) in self.stars.iter().enumerate() {
            let (x, y) = star.at(t, w, h);
            let alpha = star.alpha(t);
            // The tile repeats on windows bigger than it.
            for dx in [-TILE_W, 0., TILE_W] {
                for dy in [-TILE_H, 0., TILE_H] {
                    let (px, py) = (x + dx, y + dy);
                    if px < -10. || py < -10. || px > w + 10. || py > h + 10. {
                        continue;
                    }
                    let flare = if dx == 0. && dy == 0. { flare[i] } else { 0. };
                    stars.push(StarDot {
                        centre: (px, py),
                        radius: star.radius,
                        alpha,
                        tint: star.tint,
                        flare,
                    });
                }
            }
        }
        Frame {
            stars,
            strokes,
            heads,
        }
    }
}

fn paint(frame: Frame, bounds: Bounds<Pixels>, window: &mut Window) {
    window.paint_quad(fill(
        bounds,
        linear_gradient(
            180.,
            linear_color_stop(rgb(SKY_TOP), 0.),
            linear_color_stop(rgb(SKY_BOTTOM), 1.),
        ),
    ));
    let at = |(x, y): (f32, f32)| bounds.origin + point(px(x), px(y));
    let circle = |window: &mut Window, centre: (f32, f32), radius: f32, color: Hsla| {
        let bounds = Bounds::centered_at(at(centre), size(px(radius * 2.), px(radius * 2.)));
        window.paint_quad(fill(bounds, color).corner_radii(px(radius)));
    };

    // Arcs behind the stars: a faint wide stroke for glow, a thin one on top.
    let arc_color: Hsla = rgb(ARC_COLOR).into();
    for &Stroke {
        from,
        control,
        to,
        fade,
    } in &frame.strokes
    {
        for (width, alpha) in [(3., 0.06 * fade), (1., 0.7 * fade * fade)] {
            let mut path = PathBuilder::stroke(px(width));
            path.move_to(at(from));
            path.curve_to(at(to), at(control));
            if let Ok(path) = path.build() {
                window.paint_path(path, arc_color.opacity(alpha));
            }
        }
    }
    for &head in &frame.heads {
        circle(window, head, 1.6, arc_color.opacity(0.9));
    }

    for StarDot {
        centre,
        radius,
        alpha,
        tint,
        flare,
    } in frame.stars
    {
        let alpha = (alpha + flare).min(1.);
        // A halo for the bigger stars and flaring ones: two faint, wider circles.
        if radius > 1.1 || flare > 0. {
            circle(
                window,
                centre,
                radius * 4. + flare * 6.,
                tint.opacity(alpha * 0.05),
            );
            circle(
                window,
                centre,
                radius * 2.2 + flare * 3.,
                tint.opacity(alpha * 0.12),
            );
        }
        circle(window, centre, radius + flare * 0.8, tint.opacity(alpha));
    }
}

impl Render for NightSky {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let moving = !cx.reduce_motion();
        self.tick(moving);
        // The sky fills the window, so its size is the window's, and window
        // pixels (the form's bounds) are sky pixels.
        let viewport = window.viewport_size();
        let (w, h) = (f32::from(viewport.width), f32::from(viewport.height));
        if moving {
            self.update_arcs(w, h);
            // Draw again next frame; with reduce motion, the sky waits
            // until something else redraws the window (a setting changing).
            window.request_animation_frame();
        }
        let frame = self.frame(w, h);
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| paint(frame, bounds, window),
        )
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::{ARC_MAX_LENGTH, ARC_MIN_LENGTH, Arc, Rect, Rng, SEED, make_stars, pick_pair};
    use super::{quad_at, quad_control};

    #[test]
    fn same_numbers_as_the_preview() {
        // The preview's rng(7) starts with these (from running it in node).
        let mut rng = Rng(7);
        for expected in [0.137_064_17, 0.451_082_26, 0.998_101_3] {
            assert!((rng.next() - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn arcs_keep_clear_of_the_form() {
        let stars = make_stars(SEED);
        let (w, h) = (1200., 800.);
        let form = Rect {
            left: 400.,
            top: 300.,
            right: 800.,
            bottom: 500.,
        };
        let mut rng = Rng(1);
        let mut found = 0;
        for n in 0..200 {
            let t = n as f32 * 0.37;
            let bow = if n % 2 == 0 { 0.3 } else { -0.3 };
            let Some((a, b)) = pick_pair(&stars, t, w, h, Some(form), bow, &mut rng) else {
                continue;
            };
            found += 1;
            let (pa, pb) = (stars[a].at(t, w, h), stars[b].at(t, w, h));
            let c = Arc {
                a,
                b,
                start: t,
                bow,
            }
            .control(pa, pb);
            for i in 0..=8 {
                assert!(!form.contains(quad_at(pa, c, pb, i as f32 / 8.)));
            }
            let length = (pb.0 - pa.0).hypot(pb.1 - pa.1);
            assert!((ARC_MIN_LENGTH..ARC_MAX_LENGTH).contains(&length));
        }
        // Most tries find a pair: the test checks something.
        assert!(found > 150, "only {found} pairs");
    }

    #[test]
    fn a_piece_of_a_curve_is_the_same_curve() {
        let (p0, c, p1) = ((0., 0.), (50., 80.), (100., 0.));
        let (u0, u1) = (0.2, 0.7);
        let piece = quad_control(p0, c, p1, u0, u1);
        let (s, e) = (quad_at(p0, c, p1, u0), quad_at(p0, c, p1, u1));
        // Halfway along the piece is the curve at halfway between u0 and u1.
        let mid = quad_at(s, piece, e, 0.5);
        let expected = quad_at(p0, c, p1, (u0 + u1) / 2.);
        assert!((mid.0 - expected.0).abs() < 1e-4 && (mid.1 - expected.1).abs() < 1e-4);
    }
}
