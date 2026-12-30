//! Supervised Windows runs only. Persist a bounded rolling tail even if the
//! guest stops abruptly. Record before drawing any test overlays.
use std::{
    cell::RefCell,
    fs::File,
    io::{Seek, SeekFrom, Write},
    time::Instant,
};

const SLOT: usize = 320 * 480 * 3 + 32;
const SLOTS: usize = 94;
const SMALL: usize = 160 * 120 * 3 + 32;
const DETAILS: u64 = 14;
const DETAIL_MS: u64 = 250;
const AFTER_MS: u64 = 1500;
const LIMIT: u64 = 192 * 1024 * 1024;
type Groups = &'static [(&'static str, &'static str)];
struct Recorder {
    end: u64,
    id: u32,
    title: &'static str,
    groups: Groups,
    manual: bool,
    start: Instant,
    tail: File,
    marks: File,
    log: File,
    next: u64,
    index: u64,
    offsets: [u64; SLOTS],
    details: u64,
    next_detail: u64,
    count: u32,
    until: u64,
    fast: bool,
    frames: u32,
    bytes: u64,
    post: u64,
    failed: bool,
}
thread_local! {static REC:RefCell<Option<Recorder>>=const{RefCell::new(None)};}
pub fn start(clock: Instant, digest: &str, manual: bool, end: u64) -> std::io::Result<()> {
    let (id, title, groups) = identity(digest);
    let r = Recorder {
        end,
        id,
        title,
        groups,
        manual,
        start: clock,
        tail: File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open("tail.rgb")?,
        marks: File::create_new("marks.rgb")?,
        log: File::create_new("marks.txt")?,
        next: 0,
        index: 0,
        offsets: [0; SLOTS],
        details: 0,
        next_detail: 0,
        count: 0,
        until: 0,
        fast: false,
        frames: 0,
        bytes: 0,
        post: 0,
        failed: false,
    };
    writeln!(&r.log, "TAIL2 {SLOTS} {SMALL} {DETAILS} {SLOT}")?;
    REC.with(|c| *c.borrow_mut() = Some(r));
    Ok(())
}
fn interval(fast: bool) -> u64 {
    if fast {
        32
    } else {
        66
    }
}
fn slot(i: u64) -> u64 {
    i % SLOTS as u64 * SMALL as u64
}
fn detail_slot(i: u64) -> u64 {
    (SMALL * SLOTS) as u64 + i % DETAILS * SLOT as u64
}
fn thumbnail(w: u32, h: u32) -> (u32, u32, u32, u32) {
    let (a,b) = if w * 120 > h * 160 {
        (160, (h * 160 / w).max(1))
    } else {
        ((w * 120 / h).max(1), 120)
    };
    ((160-a)/2, (120-b)/2, a,b)
}
fn history(t: u64, now: u64) -> bool {
    t <= now && now - t <= 3000
}
impl Recorder {
    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    fn save(&mut self, packet: &[u8]) -> std::io::Result<()> {
        if self.bytes + packet.len() as u64 > LIMIT {
            return Err(std::io::Error::other("capture budget"));
        }
        self.marks.write_all(packet)?;
        self.bytes += packet.len() as u64;
        self.frames += 1;
        Ok(())
    }
    fn mark(&mut self, fast: bool) -> std::io::Result<()> {
        use std::io::Read;
        let now = self.now();
        if self.count > 0 && now < self.until {
            self.fast |= fast;
            self.post = 0;
            self.until = now + AFTER_MS;
            return writeln!(self.log, "EXTEND {} {now} {}", self.count, self.fast);
        }
        self.count += 1;
        self.fast = fast;
        self.until = now + AFTER_MS;
        self.frames = 0;
        self.post = 0;
        writeln!(self.log, "MARK {} {now} {fast} {}", self.count, self.bytes)?;
        let mut buf = vec![0; SLOT];
        let mut prev = None;
        for i in self.index.saturating_sub(SLOTS as u64)..self.index {
            let offset = self.offsets[i as usize % SLOTS];
            if offset == u64::MAX { continue; }
            self.tail.seek(SeekFrom::Start(offset))?;
            self.tail.read_exact(&mut buf[..32])?;
            if u64::from_le_bytes(buf[20..28].try_into().unwrap()) != i { continue; }
            let t = u64::from_le_bytes(buf[..8].try_into().unwrap());
            if !history(t, now) || (!fast && offset < detail_slot(0) && prev.is_some_and(|v| t < v + 60)) {
                continue;
            }
            let n = u32::from_le_bytes(buf[16..20].try_into().unwrap()) as usize;
            if n > SLOT - 32 {
                continue;
            }
            self.tail.read_exact(&mut buf[32..32 + n])?;
            self.save(&buf[..32 + n])?;
            prev = Some(t);
        }
        Ok(())
    }
    fn frame(&mut self, now: u64, w: u32, h: u32, rgba: &[u8]) -> std::io::Result<()> {
        let detail = now >= self.next_detail;
        let first = now < self.until && self.post == 0;
        let native = detail || first;
        let (dw, dh) = if w > h { (480u32, 320u32) } else { (320, 480) };
        let scale = (dw as f32 / w as f32).min(dh as f32 / h as f32).min(1.);
        let (a, b) = (
            ((w as f32 * scale) as u32).max(1).min(dw),
            ((h as f32 * scale) as u32).max(1).min(dh),
        );
        let (x0,y0,sw,sh) = if native { (0,0,a,b) } else { thumbnail(w,h) };
        let (a,b) = if native { (a,b) } else { (160,120) };
        let mut buf = Vec::with_capacity(if native { SLOT } else { SMALL });
        buf.extend(now.to_le_bytes());
        buf.extend(a.to_le_bytes());
        buf.extend(b.to_le_bytes());
        buf.extend((a * b * 3).to_le_bytes());
        buf.extend(self.index.to_le_bytes());
        buf.extend(*b"ID28");
        buf.resize(32 + (a*b*3) as usize, 0);
        for y in 0..sh {
            for x in 0..sw {
                let off = (((h - 1 - y * h / sh) * w + x * w / sw) * 4) as usize;
                let dst = 32 + (((y+y0)*a+x+x0)*3) as usize;
                buf[dst..dst+3].copy_from_slice(&rgba[off..off + 3]);
            }
        }
        // A mark can force a detail frame between periodic samples. Keep
        // those extra frames in the burst only, never evict a history slot.
        if detail || !first {
            let offset = if detail {
                let pos = detail_slot(self.details);
                self.details += 1;
                self.next_detail = now + DETAIL_MS;
                pos
            } else { slot(self.index) };
            self.offsets[self.index as usize % SLOTS] = offset;
            self.tail.seek(SeekFrom::Start(offset))?;
            self.tail.write_all(&buf)?;
        } else {
            self.offsets[self.index as usize % SLOTS] = u64::MAX;
        }
        self.index += 1;
        if now < self.until && (now >= self.post || detail) {
            self.save(&buf)?;
            self.post = now + if self.fast { 32 } else { 64 };
        }
        self.next = now + interval(true);
        Ok(())
    }
}
pub fn command(key: u8) {
    REC.with(|c| {
        if let Some(r) = c.borrow_mut().as_mut() {
            if r.failed {
                return;
            }
            if r.mark(key == 1).is_err() {
                r.failed = true
            }
        }
    })
}
pub fn due(now: u64) -> bool {
    REC.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|r| !r.failed && now >= r.next)
    })
}
pub fn frame(now: u64, w: u32, h: u32, rgba: &[u8]) {
    REC.with(|c| {
        if let Some(r) = c.borrow_mut().as_mut() {
            if !r.failed && now >= r.next && r.frame(now, w, h, rgba).is_err() {
                r.failed = true
            }
        }
    })
}
#[test]
fn phase28_mark_tail_and_timing() {
    assert_eq!(AFTER_MS, 1500);
    assert_eq!(thumbnail(320,480), (40,0,80,120));
    assert_eq!(thumbnail(480,320), (0,7,160,106));
    assert_eq!(detail_slot(DETAILS), detail_slot(0));
    assert!(DETAILS * DETAIL_MS > 3000);
    assert!(detail_slot(DETAILS-1) + (SLOT as u64) < 12 * 1024 * 1024);
    assert_eq!(slot(SLOTS as u64), 0);
    assert!(history(1, 3001) && !history(1, 3002) && !history(4000, 1));
    assert!(interval(true) < interval(false));
    assert!(SLOTS as u64 * interval(true) >= 3000);
}

use std::cell::Cell;
thread_local! {
 static TYPING:Cell<bool>=const{Cell::new(false)};
}
pub fn typing(on: bool) {
    TYPING.with(|v| v.set(on))
}
pub fn key(code: sdl2::keyboard::Scancode) -> bool {
    use sdl2::keyboard::Scancode as K;
    if !matches!(code, K::O | K::P) || TYPING.with(Cell::get) || !active() {
        return false;
    }
    command((code == K::P) as u8);
    true
}
fn active() -> bool {
    REC.with(|c| c.borrow().is_some())
}
fn scaled(w: u32, h: u32, live: bool) -> (u32, u32) {
    match (w, h, live) {
        (480, 320, true) => (720, 480),
        (320, 480, true) => (480, 720),
        _ => (w, h),
    }
}
// The child control occupies reserved client space above the GL viewport.
fn dimensions(w: u32, h: u32, header: u32) -> (u32, u32, u32, u32) {
    let (w, h) = scaled(w, h, header != 0);
    (0, header, w, h)
}
fn header_height(groups: Groups) -> u32 {
    if groups.is_empty() {
        78
    } else {
        118
    }
}
pub fn input_rect(w: u32, h: u32) -> (u32, u32, u32, u32) {
    let header = REC.with(|c| c.borrow().as_ref().map_or(0, |r| header_height(r.groups)));
    dimensions(w, h, header)
}
pub fn client_size(w: u32, h: u32) -> (u32, u32) {
    let (_, y, w, h) = input_rect(w, h);
    (w, y + h)
}
#[test]
fn phase28_header_client_top_and_bottom_origins() {
    assert_eq!(dimensions(320, 480, 118), (0, 118, 480, 720));
    assert_eq!(dimensions(480, 320, 118), (0, 118, 720, 480));
    assert_eq!(dimensions(320, 480, 78), (0, 78, 480, 720));
    assert_eq!(dimensions(320, 480, 0), (0, 0, 320, 480));
    for (w, h) in [(320, 480), (480, 320)] {
        let (_, y, vw, vh) = dimensions(w, h, 118);
        for n in 0..h {
            let mouse = y + (n * vh + h / 2) / h;
            assert_eq!(((mouse - y) * h + vh / 2) / vh, n);
        }
        assert_eq!(vw * h, vh * w);
    }
}
pub fn native(v: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
    if !active() {
        return v;
    }
    match v {
        (0, 0, 720, 480) => (0, 0, 480, 320),
        (0, 0, 480, 720) => (0, 0, 320, 480),
        _ => v,
    }
}
#[test]
fn phase28_live_only_uniform_zoom() {
    for (w, h) in [(320, 480), (480, 320)] {
        let (a, b) = scaled(w, h, true);
        assert_eq!(a * h, b * w);
        assert_eq!(scaled(w, h, false), (w, h));
        for point in 0..w {
            let physical = (point as f32 * a as f32 / w as f32).round();
            assert_eq!((physical * w as f32 / a as f32).round() as u32, point)
        }
    }
    assert_eq!(scaled(768, 1024, true), (768, 1024));
}

fn identity(digest: &str) -> (u32, &'static str, Groups) {
    match digest {
        "2F7CCA5F601DC784728BAC52D053C7F7135914DBF07CCECD28A89182D77FF6DC" => {
            (110, "Action Block Buster", &[])
        }
        "58EF443F04F0243663F8A642DD5AE727464B32999D5C0A131228465DDDAD7485" => {
            (119, "Boomerang Blast", &[])
        }
        "CB7D8ECAE633F20D33627ABF712CD83C144B4C78F5B3AA247166E29BE7A2E7B4" => (88, "Bounce", &[]),
        "43ACB62251FA253BBC03FAFDC04282887B096DA8FB36E827780E663860A84942" => (70, "Cordy", &[]),
        "AB4583C12761C81C23C96518B4BF240A1AD740C6715AD7BB2195824525399E46" => {
            (42, "Highway Rider", &[])
        }
        "AB3DF86071DE9479885583D26776019B6BD27727535D961469C65AAA7A73DAAC" => {
            (116, "Mage Gauntlet", &[])
        }
        "A2565B49AEE95809B1751C64D44E8D370C6685F7AA283F9A66908FBD52D36C4D" => {
            (64, "Pro Zombie Soccer", &[])
        }
        "EB07E7252D30D532B4AC89BC61492026495A0F25BF6020EB90C5E84B87E14C44" => {
            (15, "Solomon’s Boneyard", &[])
        }
        "2C8B46949E4CB2DF61DA853F1626B6AF5776B3D87F9381676480A32B58483CA0" => {
            (22, "Zombie Crisis 3D", &[])
        }
        "562C620E8BE2DBBC997B87139F0F512191187E3D195C714A911CCD975C69E0A3" => {
            (60, "100 Floors", &[])
        }
        "7A23BAF5127FF7B8A9327A754FCA578B1E324311A94B4E4E45B7A370A3CC4615" => {
            (41, "Boom Land", &[])
        }
        "B1F4F25EBDBE39A980908DD780316A900589E771F3028A9F54E7AD20D83A47FC" => {
            (67, "Carnival Games", &[])
        }
        "A648540C85A67F75DD57311EA1EE8ADF4290F90332F0A59CE765330717F61CDF" => {
            (8, "Enviro-Bear 2010", &[])
        }
        "0EA665B6128E19E90CFC8BD48C08AD96942FC59D9526F2C3BE9236BF49F4FD66" => {
            (19, "Escape Norm’s World", &[])
        }
        "86F57AF18F4531AA50EFEA61605083A71251D1B1A4FFC29D374772735A5C9327" => {
            (62, "Fly, Kiwi, Fly!", &[("W A S D", "Tilt")])
        }
        "4CBAE0A506332F4732CED8FF168A4A2E197B6DDF6DACCA6B1B79B7FE812A5852" => {
            (122, "Riddim Ribbon", &[("A D", "Tilt"), ("← →", "Tilt"), ("Mouse", "Tap")])
        }
        "2A1B3D3D2627BA424888B98E1AF4B325A9BD50101DFCF2DE4E331F67B62F7731" => {
            (20, "Shaky Summit", &[])
        }
        "082FA25251BD9D4685B3AA81B5F24ED716BDE7B3D76DD2A2C426234CBFB34049" => {
            (66, "Sky Burger", &[])
        }
        "2C4D5E2047AFE4E394BFF722A2388B9BC79EE053E2B11CB7691778FFC39479DE" => {
            (99, "Snoticles", &[])
        }
        "A3DE0A95DBF5DDEB701F25136B22859E092E7EFA9A5E62F208ED2BDAA012BE64" => {
            (78, "Tesla Wars", &[])
        }
        "01F0DBA8F380AA25E5A2EF1B88E870581076A3C76362B51DF419AB205D406BA8" => (54, "Toy Bot", &[]),
        "4516B0DB621762F46A0B22A0C385869D0ED4B9F9022B5633BB75A34600AF03E6" => {
            (55, "Toy Bot 2", &[])
        }
        "06C4B27460CE284EC9786627709FFB61584CB282A91CCA65BDFB735D5A1555BD" => (97, "Warheads", &[]),
        "16B27C9A0D4FFE219C5D097596E35A0EC6A43147342462EC5F2A48E8768CD813" => (1, "AEROX", &[]),
        "7E3CA8B116A6BBE8E242DB780B51BEBEF6858BFFC1E5BBD15CA639206436097E" => {
            (50, "Battle Bears −1", &[])
        }
        "029BB61026CD8F429C49E5DDF31342E4289441CCBC6307235FA80A49742B46BD" => {
            (84, "Catacombs", &[])
        }
        "F026F62B0820BFDCBC5CDD75B41C347CE2F04819D0A0EBCED677408F583B8492" => {
            (89, "Clowning Around", &[])
        }
        "93A423B5311610211A5F880BD195C976AFC493C174C1EBD4684DB323028BF170" => {
            (107, "Karnival", &[])
        }
        "2F329CF82BECEA886F420355AEB3DF9E711C4754805B9B2EB973F9A812C77B47" => {
            (111, "Real Racing", &[])
        }
        "3B3997FE08E1CB539B84FFB88A907812FB05721CD8A338F30180C2538A55D6CA" => {
            (43, "Slingshot Racing", &[])
        }
        "73D6622A55B3E3C7E2BDBEFAE00B3B4E228067A804C262EB2F0C7A6D0078A0CA" => {
            (94, "Devil May Cry 4", &[])
        }
        "004F7E314102D338167E17FD9199E87FEBF21C56C96150FB8F225A8046775681" => (80, "Fragger", &[]),
        "3C13257F6CB80E961C64CE41D26DA525618D7D43A0555539A136994D5CBBF519" => {
            (77, "Gravity Guy", &[])
        }
        "8F0447F87D86CB2A735834AFB6DC1425B0B33DE1DEECDBCDCF0802B28AF79690" => {
            (124, "Parachute Ninja", &[])
        }
        "9654F63D1A5A75E512F6AAD5EBD2EC287CECB2E7700FA0A6CFD2C4EE77F1645D" => {
            (112, "Real Racing GTI", &[])
        }
        "95C069C7208CD8194ABE129A921D499644DA79A47224AAEB22C22CDC44B8DF55" => (102, "Rolando", &[]),
        "5DC6E4F31095EB033E106B9AF90ED080BA52F27BEF877FA55D8C1C88E3225862" => {
            (109, "Ski Jumping Winter Sports 2011", &[])
        }
        "671F20109F7925122526DC4C7C458A5CCBA168E9D553FFCBA3C65B05F853173F" => {
            (21, "Zombie Attack!", &[])
        }
        "469A724851E72A5E520241E19011D3CC690737ACF56DD1EF308CA85E9C2E14CA" => {
            (123, "Blockoban Premium", &[])
        }
        "43037CF0BE3739C2844EE9D8D9EDFCA3C7ED9704BCB9A25B98D52E3A9FEB3176" => {
            (37, "HyperBowl 2.5", &[])
        }
        "F513D7A755563954AD6BAAA2112680A2072C21FA6EFDC41D4AA61ECCA7197A61" => {
            (61, "Mega Jump", &[])
        }
        "6D5EA47F2C75A383E4D153F0B632AAEFEC509FEC1B5C20928FC11ABB8E0B88E8" => (
            101,
            "Scoops",
            &[("A D", "Tilt"), ("← →", "Tilt"), ("Mouse", "Tap")],
        ),
        "B21FD6A1EE9C15E46B99F478811AC18A8B358466E885A5EECD7BD4962166E039" => (
            93,
            "Zombieville USA 2",
            &[
                ("W A S D", "Move"),
                ("Space", "Bat"),
                ("Mouse", "Other actions"),
            ],
        ),
        "5A2898B514B5862200205415182B12627B8C841B007B62E8C389D0183CE1668B" => {
            (95, "Crazy Pinball Jungle", &[])
        }
        "32737D73EC4150B87BF7A28BC8D7743593B3427B33A92930607881886CF3066B" => (3, "Eenies", &[]),
        "CA548FCF1142089F6A7393D11A0DBBFEBBD0CC5F7EB36E5EE2D1ABC0FF51A293" => {
            (91, "Steam Wars", &[])
        }
        "821515757D394C78A542DC97D582E8F80A4B891AF2989D199ED235A553908912" => {
            (114, "Where’s My Head?", &[])
        }
        "9EC9DB2AB616729763F2568A6B70CC859D9BFA1A7AF410B368D053D90AE73209" => (
            86,
            "Bike Race Pro",
            &[("A D", "Lean"), ("Mouse", "Throttle or brake")],
        ),
        "0E9EFE2E46F14EC2C399C2891F30BEEAB1802B2625638A41AA54C3943036C90F" => {
            (17, "Zombie Crisis Prologue", &[])
        }
        "A07EA05BB0D35B29420D30AAE5F81387985C7F15F5A6700F5365EEA73B64CE50" => {
            (72, "Car Jack Streets", &[])
        }
        "488CAFB4DB335714E9EF7AFE5C5F4856A97879F199CE877E4AC755C2F2B291D8" => (57, "Minigore", &[]),
        "29C29C28F10F3B60EAF44C5681F0E81EF08E4A5C5C2B8C780B5F6D9921758D73" => {
            (9, "Bug Heroes", &[("W A S D", "Move"), ("← ↑ ↓ →", "Aim")])
        }
        "3724049BB2472BE732DBCAF5B8496E4946379E4AA79E42954DE6EA1CAD2236A9" => (68, "Topple", &[]),
        "C6E524FF2830CAC74391403B1D7284C617CFAA5B1080BD630B7A207BB61BADFD" => {
            (18, "Zombie Attack! 2nd Wave", &[])
        }
        "72F7237CB4A3C57B1E39E62F3283EA2A5A18F1831FAD110741B3669B679F3850" => (2, "Demolish", &[]),
        "BB62BB84D474767AFC0CCCE9583DAA1DD4F40F3E6105726AE423879092BF454C" => {
            (40, "Legendary Wars", &[])
        }
        "6260746D1D7DEA4E4C14136DB6F2BA6BDDA290E4201D0A27501B6B8840649E1E" => (59, "GravBot", &[]),
        "F29A2A439911B7080219795CD7D4585D72A72BF86BD9208D741767AB896C88BE" => {
            (121, "Crazy Pinball Galaxy", &[])
        }
        "298BC155633D48DD2CE1E5B38BF4B12F4A2758D71460B6BC504253A55582036B" => {
            (79, "RoboKill", &[("W A S D", "Move"), ("← ↑ ↓ →", "Fire")])
        }
        "25A7BF3FA21F77BED57CE7D84E81527D799D05E89BDF8190AFC02C3E0962B4ED" => (26, "CataGugl", &[]),
        "6D5F0BB523D559DAFD03B851157838DD48399102AD6072D1D0D8403BD025B9EF" => {
            (120, "Crazy Pinball Deep Blue", &[])
        }
        "80581881DBCF8708223A7DD1C5E81D35259F3403C40ADF4F261C7F52C9FA52E7" => (24, "Flight!", &[]),
        "0596A04245A563A26DD1CD919AB3159846061382F2E7B96054E5572911D43833" => (13, "Eden", &[]),
        "FB933A031049F46EA5F26C4E08718DB08F891E3FBAF4453DC01FADE881B3EA88" => (106, "Kiko", &[]),
        "6C5DCB2439E82C7119F6446D54063AD0320C787FBD996FD76571B6368940E0D3" => {
            (69, "100 Chambers", &[])
        }
        "B2840B68932BE231DFB8310A689FEF7A639193F0EEAB21BA23C36AA45491E602" => {
            (4, "8bit Ninja", &[])
        }
        "F5F33816D2AB378BD8832B3DC7449ED5809A4C131A91D32A997C4139ECE631D2" => {
            (25, "Paper Toss", &[])
        }
        "39AEF4555460A2355F8E6661E1F02F052BBB3D3AFEA42DABA1A6845AED345AF0" => (
            7,
            "Cube Runner II",
            &[("W A S D", "Tilt"), ("← ↑ ↓ →", "Tilt")],
        ),
        "E7A2F3BCD19890DD307A47E8F6F63D3E236DC69E64B5C6212C542D2BA745E85A" => {
            (71, "Red Ball Pro", &[])
        }
        "24921716A7EA5EB87EFCEBA1507857BC43A62CA273425A919D438E1E356E6E77" => {
            (23, "Robot Wants Kitty", &[])
        }
        "2878DA408C9AFE6A786039DF587E868561B42283FCB957A4742819082CFE9C88" => {
            (10, "Glass Tower 3", &[])
        }
        "AD41A2C6AF3EB3001A0BC0DDECEEEF37CE2799343B654F2C89321F65E5A7816A" => (34, "Pig Rush", &[]),
        "C67B21464B82B916360B8B4957ACD59D7A37ED8CE185568695F8D705A4FD70C8" => (63, "Topple 2", &[]),
        "C6C8D8BF548819D53DFF755F95653966E591DFFA3AF139E78A310C8919E3898A" => (
            6,
            "Cube Runner",
            &[("W A S D", "Tilt"), ("← ↑ ↓ →", "Tilt")],
        ),
        "0A1236BF2F5BB152F9404268EB70366764284E144270F47FB0BD621B54649B71" => {
            (53, "Ragdoll Blaster 3", &[])
        }
        "7721114AD848AFD279FAD96B477A250F6334C621816B1C8DFE6C6CCCF0813F17" => (49, "NinJump", &[]),
        "9DB47C2E838137E7E2CA13DEA07A7DE1DD5733D312EA04C623A24F463468121E" => {
            (38, "Cannon Cadets", &[])
        }
        "99C1BA5EE4EBA5DD444A322FA46F420AEB23B96924DD6A0D4E1CC44834CD07C1" => {
            (39, "Contre Jour", &[])
        }
        "145FCBFEBDA7E3466BC33CB2CE2AE3F736656B3E88AA2DA5CE9F2A592D0FBD0E" => {
            (32, "Freeballin’", &[])
        }
        "BDB43AD4392FE2F544455EDEB1EE7527E9DE360A48A4A7C5CB6DD4EC2B7ED01D" => {
            (31, "Bungee Ball Pro", &[])
        }
        "2B74437531EE2A064D2840CC58D4C20A7E89AB34EDCCCF520B6E97809D75BC65" => {
            (33, "Gears", &[("W A S D", "Tilt mode"), ("Mouse", "Swipe")])
        }
        "7DB175AFB68339BFEBA58F7972B99EACAF72F9EDA9E972F83018A42AB990978D" => {
            (46, "AbstractWar", &[])
        }
        "4A9E6BDF1D04F28DE5D0CEAADF9F01C80D337FC2AB429268EF1BBA475EA2C549" => (104, "ADD", &[]),
        "2964E62B805EE3E4F21272F7AA9150C9098D37AA7244B02FD6D5C1B9C239FFCD" => (29, "Boost 2", &[]),
        "B235313B5A459CB55E10D3C02F630A7186FD36C4F5D093D2D2ECA3107E64F579" => {
            (117, "Burnout Crash!", &[])
        }
        "2961C7CA671E0D7801F1F6940BF0F6A118C751CACF1FC65FA896D462184C2347" => {
            (85, "Daredevil Dave", &[])
        }
        "C0E48069066E12FCA0B3090AB862E29226050664B6B707AF91EC37C433FC1D80" => {
            (65, "Dungeon Raid", &[])
        }
        "DC8065B355AAD83417EB469C23F544DDD77E72D48DFDAE57651F8C722F873818" => (81, "iStunt 2", &[("A D", "Tilt"), ("← →", "Tilt"), ("Mouse", "Tap")]),
        "EEAFE6CD1E1F4C73E52A76D27517D5AB3A186D7656A920EE40B584816B5CA7CB" => (100, "Luxor", &[]),
        "CB6665A75E879D3BAF61BEF3BAA4B09F885FF0438D701BDE7762BAF2A695EB10" => {
            (105, "SpringFling", &[])
        }
        "DB3165C8150493F2CE5DAD5A73827092501EDB637241BDC0392DC82D856C7290" => {
            (56, "Super Hexagon", &[])
        }
        "F049BD892491855565FFD050337F5DBFAF4E426E4A206B2FB3B9A41BCF1D85FE" => {
            (115, "Train Conductor", &[])
        }
        "F0D07BC5B63B964728B0D193BC11A1FD39A04642B00B7BF16247DC03A135AFAD" => {
            (108, "Zenonia 2", &[])
        }
        "F0BE5932C19111DBAA346515159DC4C7CD7FB017A3CEF00EC5A9121491968528" => (127, "1000 Find Em All", &[]),
        "CDFB3D117D244272288CDE06344502FFA119E56075F4C45762BBD564EC3DF53D" => (126, "Forlorn", &[("A D", "Move"), ("Space", "Jump"), ("X", "Action"), ("Mouse", "Menus")]),
        "3FC9777AB99905164B6045217B9FEF27F15FFDCBB786B24005CC3BE3DCD52794" => (125, "Zuma HD", &[]),
        "6CF2D2E1EC7ABE460CD782C736C1C7883CF0B1FB30EF88926DC828A5650C91EA" => {
            (103, "Amateur Surgeon", &[])
        }
        "94138A59784F6F9443C6AAD822A758E71F401AFD8F2EEBF68B6ADFA8D8F0C14B" => {
            (51, "Block Blast", &[])
        }
        "A5A4F6160607B12B82EFAA193DF148BCC65D89386200B161321658223867FB55" => {
            (98, "Bring Me Sandwiches", &[])
        }
        "C80AB2384BBD3E6130F3293693ADC93B6054B75C6DFA666F2E25F0AF7B5E9046" => {
            (83, "FaceFighter", &[])
        }
        "8477AC448CABC694060F8463CD41B9313D5A701F200D76A383E32B6B39C0B00E" => {
            (73, "Granny Smith", &[])
        }
        "ABC91302AD8EF20C0A168E41D273060BC33C71C1EEAF4772B1CDAC7AF34BF788" => {
            (90, "Monsters Ate My Condo", &[])
        }
        "F9A2BF9B84BC5AD54E24B62BA190EEB074EF2F500AB8C79B601AAD04BCD701F2" => {
            (47, "Pollushot", &[])
        }
        "9C162513E5A0985FD29B5FBE352F6AAF87F1A912066D3E5334E318DEC581E883" => {
            (74, "Sprinkle!", &[])
        }
        "76D1D01E9422E27EC9026BB556C03850DAC4AB88E1A99407F33D6AAFFAA8DD0C" => (58, "Swordigo", &[]),
        "4BB1AD26ED701AA143F67E69C7226C67271D7FD0A01ABCEEAFB52E03E3DE5E78" => {
            (118, "MiniGame Paradise", &[])
        }
        "45039CAA71089E1064C97DE0E4CE1082F4AEE81D5BF7983A9CB2568814965AF8" => {
            (87, "TowerMadness", &[])
        }
        "5CD73C09659326FFE0B2EB2A3A42D37ACE4A681A00F0AA3FE6FD12582F6236F6" => (45, "PUSHY", &[]),
        "7F36F74C9E0E5F6BC90FC8A976D1BCB86654E8AA810E8049C04A5863558B5F35" => (113, "Junny", &[]),
        "A55D16A3504C0A50E0BCB687E114E3A8FF8B6930384233C26145B783B7084612" => {
            (30, "Rail Rush", &[])
        }
        "D1C96A19BF8707142AFAAACF6DC9CB3E616C7956255D0DEF9D9A4A7A15A0199F" => {
            (35, "Gesundheit!", &[])
        }
        "3CBC776D9EAF295FE8C695BCF49976D3B7DD47D6BF652DA12EADC96055670130" => {
            (14, "ChuChu Rocket!", &[])
        }
        "A8F06DA0556947719C1B8A5A8C5D633FEA8A36E8C7CC352F3E9C7755304A4BFF" => (92, "Flow", &[]),
        "C02AF037093DEFD1765B70BDE4AC228B6D0F2B67744D8C1DDC4B6BD3A5C5389E" => {
            (82, "Spy Mouse", &[])
        }
        "82F91AC121FD281BA9F152B88788C2B696BF4DB18A7F11AAD85FAB4272F06D57" => {
            (75, "Box Battle Pro", &[])
        }
        "8C2131BC9B349D4EA737CCD758E6CC6FB20264AAA7547DECE0182EE99B747DDC" => {
            (16, "Collision Effect", &[])
        }
        "0B1F51491460CC2EC805358E1A60878BEB50BC78E8A5BAD4B5EE89EF0AD32C42" => {
            (52, "Falling Balls", &[])
        }
        "399DCDCBA59CB0DACCE7311391D6551AFCAC0258D047E88DFCE3A6EEC1017D63" => (12, "Canabalt", &[]),
        "E06BC31A043705D60278BD5F6B0720E0F102AA84E89206641AB9DC4ACC65CF9F" => {
            (76, "FastBall 2", &[])
        }
        "EDC693D185B5C39A607666743F42EF36BCD98CC14400CFA7501D252C96AADF99" => {
            (11, "Glow Hockey", &[])
        }
        "578EF173B60A5780C0A43E9800D86996D488767F0EAECFDA07B53C9AF6B9148C" => {
            (44, "Castle Raid", &[])
        }
        "077119BA1351F785FC1C43B2D77406D7020F1E250A17DA260A937272A47EF99B" => (27, "Addicus", &[]),
        "DF185B557BD7FB7035E542EEDF1EFAC9AF50335EF126E36209295F5BA2494724" => {
            (28, "Doodle Army", &[])
        }
        "29999A4536AED8EC0616261C88C6AC9B40E9BC3547241AFAF6A353A76E179439" => {
            (36, "HyperBowl 5.06", &[])
        }
        "D080AC8DB1439F39FB82413BA402AA005AE7DFB39D6B0D321C46D453D524C7DF" => {
            (48, "Silly Owls", &[])
        }
        "56A0EA7ACB09417C40A8E291159EA92D90443C7D4CDD1E536F19F00C4DEF69DB" => {
            (96, "StickWars", &[])
        }
        "91D600B84E5F4565ADF6F993C44902566D3E77013F421C04F036A49CA54DBDF1" => {
            (5, "Fieldrunners", &[])
        }
        _ => (0, "Unindexed package", &[]),
    }
}
pub fn takeover() -> bool {
    REC.with(|c| {
        let mut data = c.borrow_mut();
        let Some(r) = data.as_mut() else { return false };
        if r.manual {
            return false;
        }
        r.manual = true;
        true
    })
}
pub fn visible() -> bool {
    BAR.with(|c| c.try_borrow().is_ok_and(|b| b.handle != 0))
}
// One child control, clipped inside the SDL client. No desktop positioning.
use std::sync::atomic::{AtomicU32, Ordering};
type H = isize;
#[repr(C)]
#[derive(Default, Copy, Clone)]
struct Rect {
    l: i32,
    t: i32,
    r: i32,
    b: i32,
}
#[link(name = "user32")]
extern "system" {
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: H,
        menu: H,
        instance: H,
        param: H,
    ) -> H;
    fn IsWindow(w: H) -> i32;
    fn GetParent(w: H) -> H;
    fn GetForegroundWindow() -> H;
    fn GetFocus() -> H;
    fn SetFocus(w: H) -> H;
    fn SetWindowPos(w: H, z: H, x: i32, y: i32, width: i32, height: i32, flags: u32) -> i32;
    fn SetWindowLongPtrW(w: H, index: i32, value: H) -> H;
    fn DefWindowProcW(w: H, msg: u32, a: usize, b: isize) -> H;
    fn GetDC(w: H) -> H;
    fn ReleaseDC(w: H, d: H) -> i32;
    fn DrawTextW(dc: H, text: *const u16, len: i32, r: *mut Rect, flags: u32) -> i32;
    fn FillRect(dc: H, r: *const Rect, brush: H) -> i32;
    fn GetClientRect(w: H, r: *mut Rect) -> i32;

}
#[link(name = "gdi32")]
extern "system" {
    fn CreateSolidBrush(c: u32) -> H;
    fn CreatePen(style: i32, width: i32, c: u32) -> H;
    fn SelectObject(d: H, obj: H) -> H;
    fn DeleteObject(obj: H) -> i32;
    fn SetTextColor(d: H, c: u32) -> u32;
    fn SetBkMode(d: H, mode: i32) -> i32;
    fn CreateFontW(
        h: i32,
        w: i32,
        esc: i32,
        ori: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u32,
        out: u32,
        clip: u32,
        quality: u32,
        pitch: u32,
        name: *const u16,
    ) -> H;
    fn RoundRect(d: H, x: i32, y: i32, r: i32, b: i32, w: i32, h: i32) -> i32;
    fn CreateCompatibleDC(dc: H) -> H;
    fn CreateCompatibleBitmap(dc: H, w: i32, h: i32) -> H;
    fn StretchBlt(
        d: H,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        src: H,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        rop: u32,
    ) -> i32;
    fn SetStretchBltMode(d: H, mode: i32) -> i32;

    fn DeleteDC(d: H) -> i32;
}
static CLICK: AtomicU32 = AtomicU32::new(0);
// Return keyboard focus only within our already active playtest window.
// Never activate the app while the tester is typing elsewhere.
fn owns_focus(owner: H, child: H, foreground: H, focus: H) -> bool {
    owner != 0 && foreground == owner && (focus == owner || focus == child || focus == 0)
}
pub fn game_focus(sdl: bool) -> bool {
    BAR.with(|c| unsafe {
        let child = c.borrow().handle;
        if child == 0 { return sdl; }
        let owner = GetParent(child);
        let focus = GetFocus();
        if !owns_focus(owner, child, GetForegroundWindow(), focus) { return false; }
        if focus != owner { SetFocus(owner); }
        GetFocus() == owner
    })
}
#[test]
fn phase28_focus_does_not_cross_windows() {
    assert!(owns_focus(1,2,1,1));
    assert!(owns_focus(1,2,1,2));
    assert!(!owns_focus(1,2,3,1));
    assert!(!owns_focus(1,2,1,3));
    assert!(!owns_focus(0,2,0,0));
}
fn hit(width: i32, height: i32, x: i32, y: i32) -> u32 {
    if y < height - 53 || y >= height - 7 {
        return 0;
    }
    let left = if width < 850 { 163 } else { 198 };
    match x - left {
        0..=207 => 1,
        215..=392 => 2,
        _ => 0,
    }
}
unsafe extern "system" fn proc_bar(w: H, msg: u32, a: usize, b: isize) -> H {
    match msg {
        0x21 => 1, // MA_ACTIVATE, with keyboard focus on the SDL parent
        0x201 => {
            let mut r = Rect::default();
            GetClientRect(w, &mut r);
            CLICK.store(
                hit(
                    r.r * 3 / 2,
                    r.b * 3 / 2,
                    (b & 65535) as i32 * 3 / 2,
                    ((b >> 16) & 65535) as i32 * 3 / 2,
                ),
                Ordering::Relaxed,
            );
            0
        }
        0x14 => 1,
        _ => DefWindowProcW(w, msg, a, b),
    }
}
fn color(c: u32) -> u32 {
    (c & 0xff00) | ((c & 255) << 16) | (c >> 16)
}
unsafe fn paint(d: H, x: i32, y: i32, w: i32, h: i32, c: u32) {
    let b = CreateSolidBrush(color(c));
    FillRect(
        d,
        &Rect {
            l: x,
            t: y,
            r: x + w,
            b: y + h,
        },
        b,
    );
    DeleteObject(b);
}
unsafe fn pill(d: H, x: i32, y: i32, w: i32, h: i32, c: u32, edge: u32) {
    let b = CreateSolidBrush(color(c));
    let p = CreatePen(0, 2, color(edge));
    let ob = SelectObject(d, b);
    let op = SelectObject(d, p);
    RoundRect(d, x, y, x + w, y + h, 12, 12);
    SelectObject(d, ob);
    SelectObject(d, op);
    DeleteObject(b);
    DeleteObject(p);
}
unsafe fn label(d: H, x: i32, y: i32, w: i32, h: i32, t: &str, size: i32, c: u32, align: u32) {
    let mono = t.starts_with('#') || t.contains(':') || t.chars().count() == 1;
    let font: Vec<u16> = if mono { "Consolas\0" } else { "Segoe UI\0" }
        .encode_utf16()
        .collect();
    let f = CreateFontW(
        -size,
        0,
        0,
        0,
        if mono || size >= 19 { 700 } else { 600 },
        0,
        0,
        0,
        1,
        0,
        0,
        5,
        0,
        font.as_ptr(),
    );
    let old = SelectObject(d, f);
    let text: Vec<u16> = t.encode_utf16().collect();
    SetTextColor(d, color(c));
    DrawTextW(
        d,
        text.as_ptr(),
        text.len() as _,
        &mut Rect {
            l: x,
            t: y,
            r: x + w,
            b: y + h,
        },
        align | 4 | 32 | 2048 | 32768,
    );
    SelectObject(d, old);
    DeleteObject(f);
}
#[derive(Clone, Copy)]
struct Display {
    start: Instant,
    end: u64,
    id: u32,
    title: &'static str,
    groups: Groups,
    frames: u32,
    count: u32,
    until: u64,
    fast: bool,
    failed: bool,
    manual: bool,
}
impl From<&Recorder> for Display {
    fn from(r: &Recorder) -> Self {
        Self {
            start: r.start,
            end: r.end,
            id: r.id,
            title: r.title,
            groups: r.groups,
            frames: r.frames,
            count: r.count,
            until: r.until,
            fast: r.fast,
            failed: r.failed,
            manual: r.manual,
        }
    }
}
#[derive(Default)]
struct Bar {
    handle: H,
    width: i32,
    feed: Option<std::sync::mpsc::SyncSender<Display>>,
}
thread_local! {static BAR:RefCell<Bar>=RefCell::new(Bar::default());}
const GREEN: u32 = 0x285949;
const WHITE: u32 = 0xedf3fa;
const INK: u32 = 0x181d24;
unsafe fn render(d: H, width: i32, height: i32, r: &Display, now: u64, lit: bool) {
    SetBkMode(d, 1);
    let narrow = width < 850;
    let left = if narrow { 163 } else { 198 };
    let bottom = height - 60;
    paint(d, 0, 0, width, height, INK);
    label(d, 18, 0, 115, 56, "P L A Y T E S T", 14, 0xabc1d9, 0);
    let remaining = r.end.saturating_sub(now).div_ceil(1000);
    if remaining <= 30 {
        label(
            d,
            140,
            0,
            104,
            56,
            &format!("{remaining}s left"),
            16,
            0xffcc89,
            0,
        );
    }
    label(d, 245, 0, width - 368, 56, r.title, 22, WHITE, 2);
    pill(d, width - 108, 9, 90, 39, 0xc2ddf8, 0xc2ddf8);
    label(
        d,
        width - 108,
        9,
        90,
        39,
        &format!("#{:03}", r.id),
        28,
        INK,
        1,
    );
    paint(d, 0, 56, width, 1, 0x41474f);
    if !r.groups.is_empty() {
        label(d, 0, 84, left - 10, 24, "E L A P S E D", 14, 0xa7bdd2, 1);
        paint(d, left - 10, 57, width - left + 10, 60, GREEN);
        let mut x = left;
        for (i, (keys, action)) in r.groups.iter().enumerate() {
            let alternative = i > 0 && r.groups[i - 1].1 == *action;
            if alternative {
                label(d, x, 57, 34, 60, "or", 19, WHITE, 1);
                x += 42;
            } else if i > 0 {
                paint(d, x + 6, 72, 1, 30, 0xb1c9c1);
                x += 20;
            }
            for key in keys.split_whitespace() {
                let w = if key.chars().count() > 3 { 78 } else { 36 };
                pill(d, x, 69, w, 36, GREEN, WHITE);
                label(d, x, 69, w, 36, key, 20, WHITE, 1);
                x += w + 10;
            }
            if r.groups.get(i + 1).is_some_and(|v| v.1 == *action) {
                continue;
            }
            let w = action.len() as i32 * 11 + 6;
            label(d, x + 3, 57, w, 60, action, 19, WHITE, 0);
            x += w + 3;
        }
    }
    let clock_y = if r.groups.is_empty() { bottom } else { 109 };
    label(
        d,
        0,
        clock_y,
        left - 10,
        60,
        &format!(
            "{:02}:{:02}.{:03}",
            now / 60000,
            now / 1000 % 60,
            now % 1000
        ),
        if narrow { 24 } else { 29 },
        WHITE,
        1,
    );
    paint(d, left - 10, bottom, width - left + 10, 60, 0x43386b);
    for (x, w, k, t, fast) in [
        (left, 208, "O", "Regular capture", false),
        (left + 215, 178, "P", "Fast capture", true),
    ] {
        let on = !r.failed && now < r.until && fast == r.fast;
        pill(
            d,
            x,
            bottom + 7,
            w,
            46,
            WHITE,
            if on { 0xff7180 } else { WHITE },
        );
        pill(d, x + 6, bottom + 12, 36, 36, INK, INK);
        label(d, x + 6, bottom + 12, 36, 36, k, 20, WHITE, 1);
        let dot = if on && lit {
            0xfa182c
        } else if on {
            0x431d31
        } else {
            0xe67880
        };
        pill(d, x + 54, bottom + 24, 12, 12, dot, dot);
        label(d, x + 73, bottom + 7, w - 76, 46, t, 17, INK, 0);
    }
    let status = if r.failed {
        "Capture stopped".into()
    } else if r.count > 0 {
        format!("#{}  {} frames", r.count, r.frames)
    } else if r.manual {
        "Ready".into()
    } else {
        "Auto".into()
    };
    label(
        d,
        left + 398,
        bottom,
        width - left - 408,
        60,
        &status,
        16,
        WHITE,
        2,
    );
}
// Only the small display snapshot crosses threads. No access to GL, guest
// memory, the recorder files, or SDL from the clock worker.
fn clock_worker(win: H, owner: H, mut r: Display, rx: std::sync::mpsc::Receiver<Display>) {
    let mut shown = 0;
    unsafe {
        loop {
            match rx.try_recv() {
                Ok(next) => r = next,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            if IsWindow(win) == 0 || GetParent(win) != owner {
                break;
            }
            let mut rc = Rect::default();
            if GetClientRect(win, &mut rc) == 0 {
                break;
            }
            let (w, h) = (rc.r, rc.b);
            let dest = GetDC(win);
            if dest != 0 {
                let d = CreateCompatibleDC(dest);
                let bmp = CreateCompatibleBitmap(dest, w * 3 / 2, h * 3 / 2);
                if d != 0 && bmp != 0 {
                    let old = SelectObject(d, bmp);
                    let now = r.start.elapsed().as_millis() as u64;
                    render(d, w * 3 / 2, h * 3 / 2, &r, now, r.frames != shown);
                    shown = r.frames;
                    SetStretchBltMode(dest, 4);
                    StretchBlt(dest, 0, 0, w, h, d, 0, 0, w * 3 / 2, h * 3 / 2, 0xcc0020);
                    SelectObject(d, old);
                }
                if bmp != 0 {
                    DeleteObject(bmp);
                }
                if d != 0 {
                    DeleteDC(d);
                }
                ReleaseDC(win, dest);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
    }
}
pub fn update(raw: *mut sdl2_sys::SDL_Window) {
    if !active() {
        return;
    }
    let click = CLICK.swap(0, Ordering::Relaxed);
    if click > 0 {
        command((click - 1) as u8)
    }
    REC.with(|c| {
        let state = c.borrow();
        let Some(r) = state.as_ref() else { return };
        BAR.with(|cell| unsafe {
            let mut bar = cell.borrow_mut();
            let mut info: sdl2_sys::SDL_SysWMinfo = std::mem::zeroed();
            sdl2_sys::SDL_GetVersion(&mut info.version);
            if sdl2_sys::SDL_GetWindowWMInfo(raw, &mut info) as i32 == 0 {
                return;
            }
            let owner = std::ptr::read_unaligned(std::ptr::addr_of!(info.info).cast::<H>());
            let mut client = Rect::default();
            if owner == 0 || GetClientRect(owner, &mut client) == 0 || client.r == 0 {
                return;
            }
            let w = client.r;
            let h = header_height(r.groups) as i32;
            if bar.handle == 0 {
                let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
                // WS_CHILD | WS_VISIBLE. Coordinates relative to the game client,
                // including while the OS is running its modal window drag loop.
                let win = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    std::ptr::null(),
                    0x50000000,
                    0,
                    0,
                    w,
                    h,
                    owner,
                    0,
                    0,
                    0,
                );
                if win == 0 {
                    return;
                }
                SetWindowLongPtrW(win, -4, proc_bar as *const () as H);
                bar.handle = win;
                bar.width = w;
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                let display = Display::from(r);
                std::thread::spawn(move || clock_worker(win, owner, display, rx));
                bar.feed = Some(tx);
                log!(
                    "playtest header {} inside={} client={}x{} strip={}x{}",
                    r.id,
                    GetParent(win) == owner,
                    w,
                    client.b,
                    w,
                    h
                );
            }
            if bar.width != w {
                SetWindowPos(bar.handle, 0, 0, 0, w, h, 0x14);
                bar.width = w;
            }
            if let Some(tx) = &bar.feed {
                let _ = tx.try_send(Display::from(r));
            }
        });
    });
}
#[test]
fn phase28_clicks_only_in_capture_buttons() {
    for (width, height, left) in [(720, 177, 163), (1080, 177, 198), (720, 117, 163)] {
        assert_eq!(hit(width, height, left, height - 30), 1);
        assert_eq!(hit(width, height, left + 210, height - 30), 0);
        assert_eq!(hit(width, height, left + 220, height - 30), 2);
        assert_eq!(hit(width, height, left + 220, height - 70), 0);
        assert_eq!(hit(width, height, left + 220, height), 0);
    }
}

pub fn manual_trial(digest: &str) -> bool {
    // Manual queue only. Preserve holds for Fieldrunners, HyperBowl, Silly Owls and StickWars.
    matches!(identity(digest).0, 1..=4 | 6..=35 | 37..=47 | 49..=95 | 97..=127)
}
#[test]
fn phase28_trial_identity_preserves_holds() {
    assert!(manual_trial("CDFB3D117D244272288CDE06344502FFA119E56075F4C45762BBD564EC3DF53D"));
    assert!(!manual_trial("91D600B84E5F4565ADF6F993C44902566D3E77013F421C04F036A49CA54DBDF1"));
    assert!(!manual_trial("29999A4536AED8EC0616261C88C6AC9B40E9BC3547241AFAF6A353A76E179439"));
    assert!(!manual_trial("D080AC8DB1439F39FB82413BA402AA005AE7DFB39D6B0D321C46D453D524C7DF"));
    assert!(!manual_trial("56A0EA7ACB09417C40A8E291159EA92D90443C7D4CDD1E536F19F00C4DEF69DB"));
    assert!(manual_trial("2F7CCA5F601DC784728BAC52D053C7F7135914DBF07CCECD28A89182D77FF6DC"));
    assert!(manual_trial("58EF443F04F0243663F8A642DD5AE727464B32999D5C0A131228465DDDAD7485"));
    assert!(!manual_trial("unknown"));
    assert!(manual_trial(
        "B21FD6A1EE9C15E46B99F478811AC18A8B358466E885A5EECD7BD4962166E039"
    ));
}
