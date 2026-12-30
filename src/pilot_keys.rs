//! Windows playtest only. Screen-space positions measured in 480 x 320 frames.
use crate::window::{Coords, Event, FingerId};
use sdl2::keyboard::Scancode as K;
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Map {
    Platform,
    HorizontalTilt,
    Street,
    Robot,
    Bugs,
    Bike,
    Tilt,
}
impl Map {
    fn hint(self) -> &'static str {
        match self {
            Self::Platform => "A/D or arrows move   Space jump   X action",
            Self::HorizontalTilt => "A / D or Left / Right to tilt",
            Self::Street => "WASD move   Space bat   Mouse other buttons",
            Self::Robot => "WASD move   Arrows fire   Mouse menus",
            Self::Bugs => "WASD move   Arrows aim   Mouse menus",
            Self::Bike => "A / D lean   Mouse throttle or brake",
            Self::Tilt => "Arrows / WASD tilt   Mouse tap or drag",
        }
    }
}
struct Pad {
    mode: Map,
    last: Instant,
    start: Option<Instant>,
    tilt: Coords,
    contacts: [Option<Coords>; 3],
    text: bool,
    show: bool,
    dims: (u32, u32),
    hint: Vec<f32>,
}
thread_local! {static PAD:RefCell<Option<Pad>>=const {RefCell::new(None)};}
pub fn setup(digest: &str, live: bool) {
    PAD.with(|cell| {
        *cell.borrow_mut() = None;
        if !live {
            return;
        }
        let mode = match digest {
            "CDFB3D117D244272288CDE06344502FFA119E56075F4C45762BBD564EC3DF53D" => Map::Platform,
            "6D5EA47F2C75A383E4D153F0B632AAEFEC509FEC1B5C20928FC11ABB8E0B88E8"
            | "4CBAE0A506332F4732CED8FF168A4A2E197B6DDF6DACCA6B1B79B7FE812A5852"
            | "DC8065B355AAD83417EB469C23F544DDD77E72D48DFDAE57651F8C722F873818" => Map::HorizontalTilt,
            "B21FD6A1EE9C15E46B99F478811AC18A8B358466E885A5EECD7BD4962166E039" => Map::Street,
            "298BC155633D48DD2CE1E5B38BF4B12F4A2758D71460B6BC504253A55582036B" => Map::Robot,
            "29C29C28F10F3B60EAF44C5681F0E81EF08E4A5C5C2B8C780B5F6D9921758D73" => Map::Bugs,
            "86F57AF18F4531AA50EFEA61605083A71251D1B1A4FFC29D374772735A5C9327" => Map::Tilt,
            "9EC9DB2AB616729763F2568A6B70CC859D9BFA1A7AF410B368D053D90AE73209" => Map::Bike,
            "2B74437531EE2A064D2840CC58D4C20A7E89AB34EDCCCF520B6E97809D75BC65" => Map::Tilt,
            "C6C8D8BF548819D53DFF755F95653966E591DFFA3AF139E78A310C8919E3898A" => Map::Tilt,
            "39AEF4555460A2355F8E6661E1F02F052BBB3D3AFEA42DABA1A6845AED345AF0" => Map::Tilt,
            _ => return,
        };
        *cell.borrow_mut() = Some(Pad::new(mode));
        log!("Windows live test: {}", mode.hint());
    });
}
pub fn text(active: bool) {
    crate::marks::typing(active);
    PAD.with(|c| {
        if let Some(p) = c.borrow_mut().as_mut() {
            p.text = active;
        }
    })
}
pub fn tilt() -> Option<Coords> {
    PAD.with(|c| {
        c.borrow()
            .as_ref()
            .map(|p| p.tilt)
            .filter(|v| *v != (0., 0.))
    })
}
fn axis(x: f32, y: f32) -> Coords {
    let r = x.hypot(y).max(1.);
    (x / r, y / r)
}
fn approach(from: Coords, to: Coords, dt: f32) -> Coords {
    ramp(from, to, dt, 12.)
}
fn ramp((x, y): Coords, (a, b): Coords, dt: f32, rate: f32) -> Coords {
    let t = 1. - (-dt.clamp(0., 0.05) * rate).exp();
    let step = |x: f32, a: f32| {
        if (a - x).abs() < 0.005 {
            a
        } else {
            x + (a - x) * t
        }
    };
    (step(x, a), step(y, b))
}
impl Pad {
    fn new(mode: Map) -> Self {
        Self {
            mode,
            last: Instant::now(),
            start: None,
            tilt: (0., 0.),
            contacts: [None; 3],
            text: false,
            show: false,
            dims: (0, 0),
            hint: vec![],
        }
    }
    fn tick(
        &mut self,
        active: bool,
        down: impl Fn(K) -> bool,
        mut convert: impl FnMut(Coords) -> Coords,
        q: &mut VecDeque<Event>,
    ) {
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32();
        self.last = now;
        let key = |k| active && !self.text && down(k);
        let held = key(K::F1);
        if held && !self.show {
            self.start = Some(now)
        }
        self.show = held;
        let vector = |l, r, u, d| {
            axis(
                (key(r) as i8 - key(l) as i8) as f32,
                (key(d) as i8 - key(u) as i8) as f32,
            )
        };
        let w = vector(K::A, K::D, K::W, K::S);
        let a = vector(K::Left, K::Right, K::Up, K::Down);
        let tilt = matches!(self.mode, Map::Bike | Map::Tilt | Map::HorizontalTilt);
        self.tilt = if self.mode == Map::HorizontalTilt && active && !self.text {
            let target = axis(w.0 + a.0, 0.);
            let rate = if target.0 == 0. { 4.5 }
                else if target.0 * self.tilt.0 < 0. { 12. }
                else { 7. };
            ramp(self.tilt, target, dt, rate)
        } else if tilt && active && !self.text {
            approach(
                self.tilt,
                axis(
                    w.0 + a.0,
                    if matches!(self.mode, Map::Bike | Map::HorizontalTilt) {
                        0.
                    } else {
                        w.1 + a.1
                    },
                ),
                dt,
            )
        } else {
            (0., 0.)
        };
        let mut next = [None; 3];
        let stick = |index: usize, center: Coords, r: f32, v: Coords| {
            if v == (0., 0.) {
                None
            } else if self.contacts[index].is_none() {
                Some(center)
            } else {
                Some((center.0 + r * v.0, center.1 + r * v.1))
            }
        };
        match self.mode {
            Map::Platform => {
                let left = key(K::Left) || key(K::A);
                let right = key(K::Right) || key(K::D);
                if left != right {
                    next[0] = Some((if left { 55. } else { 141. }, 278.));
                }
                next[1] = (key(K::Space) || key(K::Up) || key(K::W)).then_some((425., 277.));
                next[2] = key(K::X).then_some((343., 277.));
            }
            Map::Street => {
                next[0] = stick(0, (74., 246.), 39., w);
                next[1] = key(K::Space).then_some((437., 279.));
            }
            Map::Robot | Map::Bugs => {
                let (x, y) = if self.mode == Map::Robot {
                    (70., 259.)
                } else {
                    (70., 249.)
                };
                next[0] = stick(0, (x, y), 42., w);
                next[1] = stick(1, (410., y), 42., a);
            }
            _ => {}
        }
        for (i, v) in next.into_iter().enumerate() {
            let v = v.map(&mut convert);
            let prev = std::mem::replace(&mut self.contacts[i], v);
            if v == prev {
                continue;
            }
            let m = HashMap::from([(FingerId::Pilot(i as u8), v.or(prev).unwrap())]);
            q.push_back(if v.is_none() {
                Event::TouchesUp(m)
            } else if prev.is_none() {
                Event::TouchesDown(m)
            } else {
                Event::TouchesMove(m)
            });
        }
    }
}
// Read only these four gameplay keys from the window's own message queue.
// SDL may have lost keyboard state during a child-control activation.
#[link(name = "user32")]
extern "system" {
    fn GetKeyState(key: i32) -> i16;
}
fn horizontal_key(k: K) -> bool {
    let vk = match k {
        K::A => 0x41, K::D => 0x44, K::Left => 0x25, K::Right => 0x27,
        _ => return false,
    };
    unsafe { GetKeyState(vk) < 0 }
}
pub fn poll(
    keys: &sdl2::keyboard::KeyboardState<'_>,
    active: bool,
    landscape: bool,
    convert: impl FnMut(Coords) -> Coords,
) -> VecDeque<Event> {
    let mut q = VecDeque::new();
    PAD.with(|c| {
        if let Some(p) = c.borrow_mut().as_mut() {
            let horizontal = p.mode == Map::HorizontalTilt;
            let previous = p.tilt.0;
            p.tick(
                active && (landscape || matches!(p.mode,Map::Tilt | Map::HorizontalTilt)),
                |k| keys.is_scancode_pressed(k) || (horizontal && horizontal_key(k)),
                convert,
                &mut q,
            );
            if horizontal && (previous == 0.) != (p.tilt.0 == 0.) {
                log!("Horizontal tilt active={} x={:.3}", active, p.tilt.0);
            }
        }
    });
    q
}

// Cache glyph runs, never touch the guest's framebuffer or sample the banner in evidence.
fn mesh(line: &str, w: f32, h: f32) -> Vec<f32> {
    let mut v = Vec::new();
    let mut rect = |x: f32, y: f32, b: f32, d: f32| {
        let (x, b, y, d) = (
            2. * x / w - 1.,
            2. * b / w - 1.,
            1. - 2. * y / h,
            1. - 2. * d / h,
        );
        v.extend_from_slice(&[x, y, x, d, b, y, b, y, x, d, b, d]);
    };
    let font =
        rusttype::Font::try_from_bytes(include_bytes!("../touchHLE_fonts/LiberationSans-Bold.ttf"))
            .unwrap();
    let line = format!("{line}    F1 help");
    let size = (w * 1.64 / line.len() as f32).min(21.);
    let scale = rusttype::Scale::uniform(size);
    let glyphs: Vec<_> = font.layout(&line, scale, rusttype::point(0., 0.)).collect();
    let length = glyphs.last().map_or(0., |g| {
        g.position().x + g.unpositioned().h_metrics().advance_width
    });
    let left = ((w - length) / 2.).floor();
    rect(left - 10., 8., w - left + 10., size + 20.);
    for g in glyphs {
        if let Some(bb) = g.pixel_bounding_box() {
            g.draw(|x, y, a| {
                if a > 0.34 {
                    let x = left + (bb.min.x + x as i32) as f32;
                    let y = 13. + size * 0.8 + (bb.min.y + y as i32) as f32;
                    rect(x, y, x + 1., y + 1.);
                }
            });
        }
    }
    v
}
pub unsafe fn draw(g: &mut dyn crate::gles::GLES, w: u32, h: u32) {
    if crate::marks::visible(){return}
    use crate::gles::gles11_raw as gl;
    PAD.with(|c| {
        let mut c = c.borrow_mut();
        let Some(p) = c.as_mut() else { return };
        let t = p
            .start
            .get_or_insert_with(Instant::now)
            .elapsed()
            .as_secs_f32();
        let a = (6. - t).clamp(0., 1.);
        if a == 0. || w == 0 || h == 0 {
            return;
        }
        if p.dims != (w, h) {
            p.dims = (w, h);
            let width = if w > h { 480. } else { 320. };
            p.hint = mesh(p.mode.hint(), width, width * h as f32 / w as f32);
        }
        g.DisableClientState(gl::TEXTURE_COORD_ARRAY);
        g.Disable(gl::TEXTURE_2D);
        g.Enable(gl::BLEND);
        g.BlendFunc(gl::ONE, gl::ONE_MINUS_SRC_ALPHA);
        g.VertexPointer(2, gl::FLOAT, 0, p.hint.as_ptr().cast());
        g.Color4f(0.02 * a, 0.05 * a, 0.1 * a, 0.92 * a);
        g.DrawArrays(gl::TRIANGLES, 0, 6);
        g.Color4f(a, a, a, a);
        g.DrawArrays(gl::TRIANGLES, 6, (p.hint.len() / 2 - 6) as _);
    });
}

#[test]
fn phase29_platform_contacts() {
    let mut p = Pad::new(Map::Platform);
    let mut q = VecDeque::new();
    p.tick(true, |k| matches!(k,K::D|K::Space|K::X), |(x,y)| (320.-y,x), &mut q);
    assert_eq!(p.contacts, [Some((42.,141.)),Some((43.,425.)),Some((43.,343.))]);
    assert_eq!(q.len(),3);
    q.clear();
    p.tick(true, |k| matches!(k,K::Right|K::Up), |(x,y)| (320.-y,x), &mut q);
    assert!(matches!(q.pop_front(),Some(Event::TouchesUp(m)) if m.contains_key(&FingerId::Pilot(2))));
    p.tick(false, |_| true, |v| v, &mut q);
    assert_eq!(p.contacts, [None;3]);
    p.text = true;
    p.tick(true, |_| true, |v| v, &mut q);
    assert_eq!(p.contacts, [None;3]);
}
#[test]
fn phase28_live_pad_two_contacts_independent_release_and_focus() {
    let mut p = Pad::new(Map::Street);
    let mut q = VecDeque::new();
    p.tick(true, |k| matches!(k, K::D | K::Space), |v| v, &mut q);
    assert_eq!(q.len(), 2);
    assert!(
        matches!(q.pop_front(),Some(Event::TouchesDown(m)) if m[&FingerId::Pilot(0)]==(74.,246.))
    );
    assert!(
        matches!(q.pop_front(),Some(Event::TouchesDown(m)) if m[&FingerId::Pilot(1)]==(437.,279.))
    );
    p.tick(true, |k| k == K::D, |v| v, &mut q);
    assert!(
        matches!(q.pop_front(),Some(Event::TouchesMove(m)) if m[&FingerId::Pilot(0)]==(113.,246.))
    );
    assert!(
        matches!(q.pop_front(),Some(Event::TouchesUp(m)) if m.contains_key(&FingerId::Pilot(1)))
    );
    p.tick(false, |_| true, |v| v, &mut q);
    assert!(matches!(q.pop_front(), Some(Event::TouchesUp(_))));
    p.text = true;
    p.tick(true, |_| true, |v| v, &mut q);
    assert!(q.is_empty());
}
#[test]
    fn phase28_cone_eases_press_and_release_but_brakes_on_reversal() {
    let mut p = Pad::new(Map::HorizontalTilt);
    let mut q = VecDeque::new();
    p.tilt = (1., 0.);
    let mut tick = |focused, held| {
        p.last = Instant::now() - std::time::Duration::from_millis(50);
        p.tick(focused, |k| Some(k) == held, |v| v, &mut q);
        p.tilt.0
    };
    let x = tick(true, None);
    assert!((0.79..0.81).contains(&x));
    assert!(tick(true, Some(K::Left)) < 0.);
    assert_eq!(tick(false, Some(K::A)), 0.);
    assert!((0.29..0.30).contains(&tick(true, Some(K::D))));
    for _ in 0..28 { tick(true, None); }
    assert_eq!(tick(true, None), 0.);
    assert!(q.is_empty());
}
#[test]
fn phase28_live_tilt_ramp_diagonal_and_help() {
    let d = axis(1., 1.);
    assert!((d.0.hypot(d.1) - 1.).abs() < 0.0001);
    let mut t = approach((0., 0.), d, 0.016);
    assert!(t.0 > 0. && t.0 < d.0 && t.0 == t.1);
    for _ in 0..60 {
        t = approach(t, (0., 0.), 0.016);
    }
    assert_eq!(t, (0., 0.));
    for m in [Map::Robot, Map::Street, Map::Bugs, Map::Bike, Map::Tilt] {
        for w in [320., 480.] {
            let data = mesh(m.hint(), w, 320.);
            assert!(data.len() > 1000 && data.iter().all(|n| n.abs() <= 1.));
        }
    }
}

pub fn enabled() -> bool {
    PAD.with(|c| c.borrow().is_some())
}

#[test]
fn phase28_board_tilt_bindings_and_focus() {
    for digest in [
        "4CBAE0A506332F4732CED8FF168A4A2E197B6DDF6DACCA6B1B79B7FE812A5852",
        "DC8065B355AAD83417EB469C23F544DDD77E72D48DFDAE57651F8C722F873818",
    ] {
        check_horizontal_bindings(digest);
    }
}

#[cfg(test)]
fn check_horizontal_bindings(digest: &str) {
    setup(digest, true);
    PAD.with(|cell| {
        let mut state = cell.borrow_mut();
        let pad = state.as_mut().unwrap();
        let mut q = VecDeque::new();
        for key in [K::A, K::Left, K::D, K::Right] {
            pad.last = Instant::now() - std::time::Duration::from_millis(50);
            pad.tick(true, |k| k == key, |v| v, &mut q);
            assert_eq!(pad.tilt.0 > 0., matches!(key, K::D | K::Right));
            assert_ne!(pad.tilt.0, 0.);
            assert_eq!(pad.tilt.1, 0.);
            pad.tick(false, |_| true, |v| v, &mut q);
            assert_eq!(pad.tilt, (0., 0.));
        }
        assert!(q.is_empty());
    });
    setup(digest, false);
    assert!(!enabled());
}
