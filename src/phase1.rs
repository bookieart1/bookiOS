//! Windows pilot only. One supervised, hash-bound game per process.
//! Inputs are unrotated guest coordinates entering UIKit, not native SDL events.
use crate::gles::{gles11_raw as gl, GLES};
use crate::window::{Event, FingerId};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    fs::File,
    io::Write,
    path::Path,
    time::Instant,
};

// One compact report per second of observed activity, with no additional
// GL reads. A pause between two presents belongs to the end of the gap.
#[derive(Default)]
struct PresentTimes {
    last_us: Option<u64>,
    start_us: u64,
    intervals: u32,
    max_gap_us: u64,
    over_50_ms: u32,
    capture_us: u64,
}

impl PresentTimes {
    fn observe(&mut self, us: u64) -> Option<Self> {
        let Some(last) = self.last_us.replace(us) else {
            self.start_us = us;
            return None;
        };
        let gap = us.saturating_sub(last);
        self.intervals += 1;
        self.max_gap_us = self.max_gap_us.max(gap);
        self.over_50_ms += u32::from(gap > 50_000);
        if us.saturating_sub(self.start_us) < 1_000_000 {
            return None;
        }
        Some(std::mem::replace(self, Self {
            start_us: us, last_us: Some(us), ..Self::default()
        }))
    }
}

#[test]
fn phase1_present_times_keep_gaps_and_capture_cost_separate() {
    let mut times = PresentTimes::default();
    assert!(times.observe(30_000).is_none());
    times.capture_us = 2_000;
    for i in 1..20 {
        assert!(times.observe(30_000 + 50_000 * i).is_none());
    }
    let normal = times.observe(1_030_000).unwrap();
    assert_eq!((normal.intervals, normal.max_gap_us, normal.over_50_ms), (20, 50_000, 0));
    assert_eq!((normal.start_us, normal.capture_us), (30_000, 2_000));
    let load = times.observe(4_030_000).unwrap();
    assert_eq!((load.intervals, load.max_gap_us, load.over_50_ms), (1, 3_000_000, 1));
    assert_eq!((load.start_us, load.capture_us), (1_030_000, 0));
}

struct Pilot {
    scripted: bool,
    tablet: bool,
    tutorial_route: bool,
    world_choice: bool,
    device_notice: bool,
    opening: bool,
    edge: Option<(usize,bool)>,
    tilt: Option<(f32, f32)>,
    motion_logged: u64,
    review_index: usize,
    briefing: Option<usize>,
    quit_sent: bool,
    adaptive: bool,
    start: Instant,
    end: u64,
    next: u64,
    layer_samples: u32,
    count: u32,
    presents: PresentTimes,
    queue: VecDeque<(u64, char, f32, f32)>,
    log: File,
    frames: File,
}
thread_local! {static STATE:RefCell<Option<Pilot>>=const{RefCell::new(None)};}
fn plan(text: &str) -> Result<(u64, VecDeque<(u64, char, f32, f32)>), String> {
    let mut parts = text.split(';');
    let end = parts
        .next()
        .unwrap()
        .parse::<u64>()
        .map_err(|_| "duration")?;
    if !(1000..=108000).contains(&end) {
        return Err("duration".into());
    }
    let mut queue = VecDeque::new();
    let mut down = false;
    let mut second = false;
    let mut last = 0;
    for entry in parts {
        let mut fields = entry.split(',');
        let t = fields.next().unwrap().parse::<u64>().map_err(|_| "time")?;
        let op = match fields.next() {
            Some("D") if !down => {
                down = true;
                'D'
            }
            // Two moves at the same timestamp while both fingers are held
            // represent a single event with a coordinate for each finger.
            Some("M") if second && t == last => match queue.back() {
                Some((_, 'M', _, _)) => 'Q',
                Some((_, 'Q', _, _)) => return Err("extra finger".into()),
                _ => 'M',
            },
            Some("M") if down => 'M',
            Some("U") if down => {
                down = false;
                'U'
            }
            Some("B") if down && !second => {
                second = true;
                'B'
            }
            Some("F") if second => {
                second = false;
                'F'
            }
            Some("P") if !down && !second => 'P',
            // Fixed synthetic name and Return go only to guest UIKit.
            Some("E") if !down => 'E',
            Some("v") if !down => 'v',
            Some("a") if !down => 'a',
            Some("n") if !down => 'n',
            Some("T") if !down => 'T',
            Some("R") if !down => 'R',
            Some("A") if !down => 'A',
            Some("G") if !down => 'G',
            Some("L") => 'L',
            _ => return Err("sequence".into()),
        };
        let x = fields.next().ok_or("x")?.parse::<f32>().map_err(|_| "x")?;
        let y = fields.next().ok_or("y")?.parse::<f32>().map_err(|_| "y")?;
        if (second && !matches!(op, 'B' | 'M' | 'Q'))
            || fields.next().is_some()
            || (op == 'L' && (x > 200.0 || y > 200.0))
            || t < last
            || t >= end
            || queue.len() >= 512
            || !(0.0..320.0).contains(&x)
            || !(0.0..480.0).contains(&y)
        {
            return Err("bounds".into());
        }
        last = t;
        queue.push_back((t, op, x, y));
    }
    if down || second {
        return Err("incomplete gesture".into());
    }
    Ok((end, queue))
}
// Immutable local test fixture from the owner's completed run. A matching
// package and an explicit saved plan are both required. No live save access.
const LEVEL_PACKAGE: &str = "78251EE707AD2593516ED4080428957FDB3D6958BE3A1B85498AB3092C0993D2";
const LEVEL_PATH: &str = "com.foundthefuture.lumi/Library/Preferences/com.foundthefuture.lumi.plist";
const LEVEL_HASH: &str = "884b7e185d5e9eaa7b46fce9f907a0c8f1ef89a42e1bff167549953c509630d8";

fn stage_level_save(dir: &Path, digest: &str, source: &Path) -> Result<(), String> {
    if digest != LEVEL_PACKAGE {
        return Err("save and package differ".into());
    }
    let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
    if format!("{:x}", Sha256::digest(&bytes)) != LEVEL_HASH {
        return Err("changed progress fixture".into());
    }
    // This must be a new isolated root. Never merge or replace an existing save.
    std::fs::create_dir(dir).map_err(|e| e.to_string())?;
    let dest = dir.join(LEVEL_PATH);
    std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
    File::create_new(dest).and_then(|mut f| f.write_all(&bytes)).map_err(|e| e.to_string())
}

fn level_fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
        .join("reload-fixture").join(LEVEL_PACKAGE).join(LEVEL_PATH)
}

#[test]
fn phase26d_load_owner_progress_copy() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("idared-progress-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let source = level_fixture();
    assert!(stage_level_save(&dir, "other", &source).is_err());
    assert!(stage_level_save(&dir, LEVEL_PACKAGE, &source.with_extension("invalid")).is_err());
    assert!(!dir.exists());
    stage_level_save(&dir, LEVEL_PACKAGE, &source).unwrap();
    assert!(stage_level_save(&dir, LEVEL_PACKAGE, &source).is_err());
    let dest = dir.join(LEVEL_PATH);
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    // Exercise the same file parser and guest defaults selectors as a reload.
    crate::frameworks::foundation::ns_user_defaults::check_saved_level(&dir, LEVEL_PATH);
    fs::remove_file(&dest).unwrap();
    for path in dest.ancestors().skip(1) {
        fs::remove_dir(path).unwrap();
        if path == dir { break; }
    }
}

// A comparison must not change guest behavior because of the chosen
// package, manual input, saved state, or the length of the recording.
// Historical lab experiments require a named, logged replay prefix.
fn replay_trials(probe: Option<&str>) -> (bool, bool, bool) {
    let scene = probe == Some("legacySceneTrial");
    (scene, scene || probe == Some("materialTrial"), probe == Some("queueTrial"))
}

#[test]
fn phase59_no_implicit_replay_trials() {
    for key in [None, Some("audioFlow"), Some("depthBase"), Some("frameAudit")] {
        assert_eq!(replay_trials(key), (false,false,false));
    }
    assert_eq!(replay_trials(Some("materialTrial")), (false,true,false));
    assert_eq!(replay_trials(Some("queueTrial")), (false,false,true));
    assert_eq!(replay_trials(Some("legacySceneTrial")), (true,true,false));
}

pub fn start(path: &Path, text: &str) -> Result<(), String> {
    let watch = text.starts_with("watch;");
    let text = text.strip_prefix("watch;").unwrap_or(text);
    let live = text.starts_with("keyboard;");
    let text = text.strip_prefix("keyboard;").unwrap_or(text);
    let resume_trial = text.starts_with("resume32;");
    let text = text.strip_prefix("resume32;").unwrap_or(text);
    let probe = ["keepLandscape","pathcopy","rottrace","pvrtcrgb","frameAudit","depth24","depthBase","audioFlow","homeReturn","legacySceneTrial","materialTrial","queueTrial"].into_iter().find(|key| text.starts_with(&format!("{key};")));
    LAUNCH_PROBE.with(|p|p.set(probe.unwrap_or("")));
    let text = if let Some(k)=probe { &text[k.len()+1..] } else { text };
    // Explicitly opt into unused load reserve. Existing observations with
    // intentional post-action recording must keep their full duration.
    let reserve = !live && probe == Some("homeReturn") && text.starts_with("reserve;");
    let text = if reserve { &text[8..] } else { text };
    let (counter, text) = if let Some(t) = text.strip_prefix("nilplus;") {
        (1, t)
    } else if let Some(t) = text.strip_prefix("nilminus;") {
        (-1, t)
    } else { (0, text) };
    let before_level = text.starts_with("beforelevel;");
    let reload = before_level || text.starts_with("reloaded;");
    let seed = text.starts_with("saved;");
    let extended = live && !watch && text=="600000";
    let (end, queue) = if extended { (600000,VecDeque::new()) } else { plan(text.strip_prefix("saved;").or_else(|| text.strip_prefix("reloaded;")).or_else(||text.strip_prefix("beforelevel;")).unwrap_or(text))? };
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(path).map_err(|e| e.to_string())?, &mut hash)
        .map_err(|e| e.to_string())?;
    let digest = format!("{:X}", hash.finalize());
    if extended && !crate::marks::manual_trial(&digest){return Err("Unapproved manual trial".into())}
    if queue.iter().any(|e| e.1 == 'G' && !bound_landmark(&digest, e.2, e.3)) {
        return Err("unbound visual checkpoint".into());
    }
    if !matches!(
        digest.as_str(),
        "0F781518B2864BFD9119E5C0313918EDD8973F3EF838E725460B0C4277B466C0" |
        "D031A32C71906BE3D60666C510BB03E366CA011BF865E88ABDE0018C31530967" |
        "F15CAC2FED1BC82E2DB4EE431408CD9C29F38307A82E9CA943DE1ADDBFD7DE1E" |
        "EA5C42CA43B1189E397075AA02EB4523D1A1F77565C7B44795BB4EA658A8FDF2" |
        "C8CAD4F568C5A718E9422AF751B4EC27D351FE060B78F3CA287718AB51E5D152" |
        "486F4740AAE9555119D418E02F1C358E4001CD0D444F6EE09F3AC74A56C735CA" |
        "828EB32E646C0FBFE281654014680F7A869838229A31C20F52B5A40BFC68789E" |
        "445DC35E96A28B4938B9DE9AACC2A79B267F47122BEEE3D06FB013D741E10D90" |
        "C9F4165AE7C60E8F3080837266F6EEABE60FE113C936D26C059F8ABC4E69FD22" |
        "2F0D761B3B1893821842DBB97FAA30516725F9F37480A07772491B022B03F61B" |
        "805180278DF700C7C8200FB5ED1790E181C0077960B63FA432D207D4A47043B7" |
        "B0A5BCCF1364CA6D7B349C2AE73DC292C42759B3CB4ED2B63E6BD988C5A31319" |
        "3FC9777AB99905164B6045217B9FEF27F15FFDCBB786B24005CC3BE3DCD52794" |
        "8F0447F87D86CB2A735834AFB6DC1425B0B33DE1DEECDBCDCF0802B28AF79690" |
        "469A724851E72A5E520241E19011D3CC690737ACF56DD1EF308CA85E9C2E14CA" |
        "4CBAE0A506332F4732CED8FF168A4A2E197B6DDF6DACCA6B1B79B7FE812A5852" |
        "F29A2A439911B7080219795CD7D4585D72A72BF86BD9208D741767AB896C88BE" |
        "6D5F0BB523D559DAFD03B851157838DD48399102AD6072D1D0D8403BD025B9EF" |
        "5972D2593BA9A1A79FD2FA335ADD460F4F830FF284757B8BD959965D4AD1CBDB" |
        "0C541D046E0748EE35592D655CF2AC968169D755DF00C8649A2152582DA14E7D" |
        "5EFD74D4B6098FBE7BCF1194FAE436B0FCE9F5659075CE7998FD045D83648A61" |
        "408FED274FF119308E711598916F71FEF3D34BE20067A82D4117391470FA8F99" |
        "F2E43F0D678D1D70BF3521C88FE71607241D03303E18541146C1260D44E05D59" |
        "243FF7D34004062BDB9F2D7D5C96545A37A3A2374372B6DACD02759DB4A13F7E" |
        "58EF443F04F0243663F8A642DD5AE727464B32999D5C0A131228465DDDAD7485" |
        "C94A28B1E706D21F4202C0DC063E2089064A2929426A581D26E0ACA27B1E782C" |
        "666393BCA627721E862E081AD389B152630ACDB4D539A49C7635C2ED14A577BC" |
        "4BB1AD26ED701AA143F67E69C7226C67271D7FD0A01ABCEEAFB52E03E3DE5E78" |
        "B235313B5A459CB55E10D3C02F630A7186FD36C4F5D093D2D2ECA3107E64F579" |
        "AB3DF86071DE9479885583D26776019B6BD27727535D961469C65AAA7A73DAAC" |
        "F049BD892491855565FFD050337F5DBFAF4E426E4A206B2FB3B9A41BCF1D85FE" |
        "7F36F74C9E0E5F6BC90FC8A976D1BCB86654E8AA810E8049C04A5863558B5F35" |
        "821515757D394C78A542DC97D582E8F80A4B891AF2989D199ED235A553908912" |
        "9654F63D1A5A75E512F6AAD5EBD2EC287CECB2E7700FA0A6CFD2C4EE77F1645D" |
        "2F329CF82BECEA886F420355AEB3DF9E711C4754805B9B2EB973F9A812C77B47" |
        "2F7CCA5F601DC784728BAC52D053C7F7135914DBF07CCECD28A89182D77FF6DC" |
        "95C069C7208CD8194ABE129A921D499644DA79A47224AAEB22C22CDC44B8DF55" |
        "6D5EA47F2C75A383E4D153F0B632AAEFEC509FEC1B5C20928FC11ABB8E0B88E8" |
        "EEAFE6CD1E1F4C73E52A76D27517D5AB3A186D7656A920EE40B584816B5CA7CB" |
        "F0D07BC5B63B964728B0D193BC11A1FD39A04642B00B7BF16247DC03A135AFAD" |
        "9EC9DB2AB616729763F2568A6B70CC859D9BFA1A7AF410B368D053D90AE73209" |
        "5DC6E4F31095EB033E106B9AF90ED080BA52F27BEF877FA55D8C1C88E3225862" |
        "6CF2D2E1EC7ABE460CD782C736C1C7883CF0B1FB30EF88926DC828A5650C91EA" |
        "4A9E6BDF1D04F28DE5D0CEAADF9F01C80D337FC2AB429268EF1BBA475EA2C549" |
        "93A423B5311610211A5F880BD195C976AFC493C174C1EBD4684DB323028BF170" |
        "029BB61026CD8F429C49E5DDF31342E4289441CCBC6307235FA80A49742B46BD" |
        "2C4D5E2047AFE4E394BFF722A2388B9BC79EE053E2B11CB7691778FFC39479DE" |
        "FB933A031049F46EA5F26C4E08718DB08F891E3FBAF4453DC01FADE881B3EA88" |
        "ABC91302AD8EF20C0A168E41D273060BC33C71C1EEAF4772B1CDAC7AF34BF788" |
        "F026F62B0820BFDCBC5CDD75B41C347CE2F04819D0A0EBCED677408F583B8492" |
        "CB7D8ECAE633F20D33627ABF712CD83C144B4C78F5B3AA247166E29BE7A2E7B4" |
        "45039CAA71089E1064C97DE0E4CE1082F4AEE81D5BF7983A9CB2568814965AF8" |
        "CB6665A75E879D3BAF61BEF3BAA4B09F885FF0438D701BDE7762BAF2A695EB10" |
        "8BD79760C9DE6385F57C9C5429E5F2F03C18C89A039BCE78E1E8BC8FE0B98824" |
        "2961C7CA671E0D7801F1F6940BF0F6A118C751CACF1FC65FA896D462184C2347" |
        "88054F2536FAC47B588E0920AFDD0F5300F09D09DD4A93379F209F18778B61E2" |
        "7B6B536B6D73ED2FD38688A9CC4B7E2E07F73F16A4F153301D708F75CD8AB085" |
        "B21FD6A1EE9C15E46B99F478811AC18A8B358466E885A5EECD7BD4962166E039" |
        "56A0EA7ACB09417C40A8E291159EA92D90443C7D4CDD1E536F19F00C4DEF69DB" |
        "06C4B27460CE284EC9786627709FFB61584CB282A91CCA65BDFB735D5A1555BD" |
        "5A2898B514B5862200205415182B12627B8C841B007B62E8C389D0183CE1668B" |
        "73D6622A55B3E3C7E2BDBEFAE00B3B4E228067A804C262EB2F0C7A6D0078A0CA" |
        "A8F06DA0556947719C1B8A5A8C5D633FEA8A36E8C7CC352F3E9C7755304A4BFF" |
        "CA548FCF1142089F6A7393D11A0DBBFEBBD0CC5F7EB36E5EE2D1ABC0FF51A293" |
        "DC8065B355AAD83417EB469C23F544DDD77E72D48DFDAE57651F8C722F873818" |
        "004F7E314102D338167E17FD9199E87FEBF21C56C96150FB8F225A8046775681" |
        "3C13257F6CB80E961C64CE41D26DA525618D7D43A0555539A136994D5CBBF519" |
        "A3DE0A95DBF5DDEB701F25136B22859E092E7EFA9A5E62F208ED2BDAA012BE64" |
        "9C162513E5A0985FD29B5FBE352F6AAF87F1A912066D3E5334E318DEC581E883" |
        "8477AC448CABC694060F8463CD41B9313D5A701F200D76A383E32B6B39C0B00E" |
        "A07EA05BB0D35B29420D30AAE5F81387985C7F15F5A6700F5365EEA73B64CE50" |
        "E7A2F3BCD19890DD307A47E8F6F63D3E236DC69E64B5C6212C542D2BA745E85A" |
        "43ACB62251FA253BBC03FAFDC04282887B096DA8FB36E827780E663860A84942" |
        "6C5DCB2439E82C7119F6446D54063AD0320C787FBD996FD76571B6368940E0D3" |
        "3724049BB2472BE732DBCAF5B8496E4946379E4AA79E42954DE6EA1CAD2236A9" |
        "B1F4F25EBDBE39A980908DD780316A900589E771F3028A9F54E7AD20D83A47FC" |
        "082FA25251BD9D4685B3AA81B5F24ED716BDE7B3D76DD2A2C426234CBFB34049" |
        "C0E48069066E12FCA0B3090AB862E29226050664B6B707AF91EC37C433FC1D80" |
        "A2565B49AEE95809B1751C64D44E8D370C6685F7AA283F9A66908FBD52D36C4D" |
        "C67B21464B82B916360B8B4957ACD59D7A37ED8CE185568695F8D705A4FD70C8" |
        "86F57AF18F4531AA50EFEA61605083A71251D1B1A4FFC29D374772735A5C9327" |
        "F513D7A755563954AD6BAAA2112680A2072C21FA6EFDC41D4AA61ECCA7197A61" |
        "76D1D01E9422E27EC9026BB556C03850DAC4AB88E1A99407F33D6AAFFAA8DD0C" |
        "488CAFB4DB335714E9EF7AFE5C5F4856A97879F199CE877E4AC755C2F2B291D8" |
        "DB3165C8150493F2CE5DAD5A73827092501EDB637241BDC0392DC82D856C7290" |
        "4516B0DB621762F46A0B22A0C385869D0ED4B9F9022B5633BB75A34600AF03E6" |
        "01F0DBA8F380AA25E5A2EF1B88E870581076A3C76362B51DF419AB205D406BA8" |
        "0A1236BF2F5BB152F9404268EB70366764284E144270F47FB0BD621B54649B71" |
        "94138A59784F6F9443C6AAD822A758E71F401AFD8F2EEBF68B6ADFA8D8F0C14B" |
        "7E3CA8B116A6BBE8E242DB780B51BEBEF6858BFFC1E5BBD15CA639206436097E" |
        "7721114AD848AFD279FAD96B477A250F6334C621816B1C8DFE6C6CCCF0813F17" |
        "F0BE5932C19111DBAA346515159DC4C7CD7FB017A3CEF00EC5A9121491968528" |
        "B45DAA4C22EFFF329CAF13F3201FB21370CE09636C053EAAED234BA4F50C986D" |
        "DC19680BB15AE8FD6F4A749FB247CEA8DE1EB22F81A8F9E7541EBE946C4B58C4" |
        "D080AC8DB1439F39FB82413BA402AA005AE7DFB39D6B0D321C46D453D524C7DF" |
        "7DB175AFB68339BFEBA58F7972B99EACAF72F9EDA9E972F83018A42AB990978D" |
        "5CD73C09659326FFE0B2EB2A3A42D37ACE4A681A00F0AA3FE6FD12582F6236F6" |
        "578EF173B60A5780C0A43E9800D86996D488767F0EAECFDA07B53C9AF6B9148C" |
        "3B3997FE08E1CB539B84FFB88A907812FB05721CD8A338F30180C2538A55D6CA" |
        "AB4583C12761C81C23C96518B4BF240A1AD740C6715AD7BB2195824525399E46" |
        "7A23BAF5127FF7B8A9327A754FCA578B1E324311A94B4E4E45B7A370A3CC4615" |
        "BB62BB84D474767AFC0CCCE9583DAA1DD4F40F3E6105726AE423879092BF454C" |
        "43037CF0BE3739C2844EE9D8D9EDFCA3C7ED9704BCB9A25B98D52E3A9FEB3176" |
        "AD41A2C6AF3EB3001A0BC0DDECEEEF37CE2799343B654F2C89321F65E5A7816A" |
        "2B74437531EE2A064D2840CC58D4C20A7E89AB34EDCCCF520B6E97809D75BC65" |
        "BDB43AD4392FE2F544455EDEB1EE7527E9DE360A48A4A7C5CB6DD4EC2B7ED01D" |
        "A55D16A3504C0A50E0BCB687E114E3A8FF8B6930384233C26145B783B7084612" |
        "2964E62B805EE3E4F21272F7AA9150C9098D37AA7244B02FD6D5C1B9C239FFCD" |
        "F5F33816D2AB378BD8832B3DC7449ED5809A4C131A91D32A997C4139ECE631D2" |
        "2C8B46949E4CB2DF61DA853F1626B6AF5776B3D87F9381676480A32B58483CA0" |
        "671F20109F7925122526DC4C7C458A5CCBA168E9D553FFCBA3C65B05F853173F" |
        "2A1B3D3D2627BA424888B98E1AF4B325A9BD50101DFCF2DE4E331F67B62F7731" |
        "0E9EFE2E46F14EC2C399C2891F30BEEAB1802B2625638A41AA54C3943036C90F" |
        "C6E524FF2830CAC74391403B1D7284C617CFAA5B1080BD630B7A207BB61BADFD" |
        "0EA665B6128E19E90CFC8BD48C08AD96942FC59D9526F2C3BE9236BF49F4FD66" |
        "A13DED20BF73AFD6D6017F8A1CA62F167CA329EDCF4CF00E47F7E502CF865D04" |
        "D1C96A19BF8707142AFAAACF6DC9CB3E616C7956255D0DEF9D9A4A7A15A0199F" |
        "C1E284CF0098AC2971BB75406CCEED86E9013D6F54D9F8E547F4534C368E6389" |
        "25A7BF3FA21F77BED57CE7D84E81527D799D05E89BDF8190AFC02C3E0962B4ED" |
        "8C2131BC9B349D4EA737CCD758E6CC6FB20264AAA7547DECE0182EE99B747DDC" |
        "D53EFE0EBB558C2F40921E33547E1D8278B747ED292BAF238ABAF7E3FBE01075" |
        "004DCF505FC9E724CB22C306F1EDD92ECB8EDFE2BD606FCD93E7B3E820725BA2" |
        "145FCBFEBDA7E3466BC33CB2CE2AE3F736656B3E88AA2DA5CE9F2A592D0FBD0E" |
        "6260746D1D7DEA4E4C14136DB6F2BA6BDDA290E4201D0A27501B6B8840649E1E" |
        "57057884B05867F4690C16027B2003514D89A4FC01015F8419DC51ED58BAD53D" |
        "C707B87D4EF8934FCC17E8B29CC0A436D6EC54747FED664D110AEC6F21F503C8" |
        "021A73F4C5676FF85940179AB049C8DAE42DC89B5517D7C84D2ABFCD8A5CB529" |
        "3AD772FE7968ACC8B0A77D4D435AA9D787E8C018E6550981F4D408B28BBF151B" |
        "F9A2BF9B84BC5AD54E24B62BA190EEB074EF2F500AB8C79B601AAD04BCD701F2" |
        "FAADA76DE44830390A9B10604AED2CDC9A97BD06EE6045306DAAC50CC6A66C41" |
        "A8F7FD1549C501B563C1E2C7D8420F1960C504874B70E4FDC5B3B1CDBB77D5D9"
            | "C92BB42003FE337743131EEA59B31F26454C7E7C1DA4DB3295800D8BE005E5B9"
            | "911568800F3C48107FCCB33E6F9F7B03A57867EC670AF294788335BC44DAD097"
            | "9FECC4A3F05D4582BC879CBE2472E51378A0AC70DB6A7CCAC4CE754B75C256E3"
            | "29E6EC59CF845001AFF0F432E81538F1A423094A5CD34478A1E596DE3F7D8D03"
            | "BC323BDE4D65A4FC15D15158357B166EAD1D27BB7296DC85E5C90F46504939FC"
            | "077119BA1351F785FC1C43B2D77406D7020F1E250A17DA260A937272A47EF99B"
            | "0B1F51491460CC2EC805358E1A60878BEB50BC78E8A5BAD4B5EE89EF0AD32C42"
            | "CC3BF4D491702A8414A51565D332370D166955DF96C7D07EEF221291468222FF"
            | "CDFB3D117D244272288CDE06344502FFA119E56075F4C45762BBD564EC3DF53D"
            | "05B5BBC0E5E24A0F74965979456366C74235C15FCF6DFB8A01D39D48D4BA4B8F"
            | "89E11C7791F6C66C504C361A816EDD650EBBECCF70D051A95B12F3A3DFF7F37E"
            | "BE0F4CC430A0340D8AFE60F37C52DAC4FB81384EF6E2316D97067535FA2CCCAD"
            | "273B1576195A66F8946820885A34D2745DA776EA727810359916299901CD7665"
            | "562C620E8BE2DBBC997B87139F0F512191187E3D195C714A911CCD975C69E0A3"
            | "F138EB76DDCA2BE124F545AFF106457FC238F59C947F71B2FFC9B44DB351AD89"
            | "A28407929B5AE9EA15CE2CF1E9DC2CB094F0E56DA7F935F4EDA9309A4D6E8338"
            | "2852FB520A9E668BB2070D6940F1E1D13659E351EE41221207DA23F1105398C2"
            | "D545BE43D4B4D8117382473258D320C500CD0C0433AEAFD05F88F63801E8D1C4"
            | "08270C29261EA93990AC9DEAAF748189136F65C5CBECD321D62FB4362054BD6A"
            | "A5A4F6160607B12B82EFAA193DF148BCC65D89386200B161321658223867FB55"
            | "E06BC31A043705D60278BD5F6B0720E0F102AA84E89206641AB9DC4ACC65CF9F"
            | "298BC155633D48DD2CE1E5B38BF4B12F4A2758D71460B6BC504253A55582036B"
            | "206E8BAB045A1AFE7AEE10F5C7553F3E805F73AB918B115A0CF37BF76D3ABA82"
            | "1BA1ECCBD4BC918E11536AE74EC9580A00A28906EA0BFB10D0008B65C497100F"
            | "4D77B08EB6DAC48F17D47FF6C3DF21D1169FA1B17926A5AC032BB92D1E722B22"
            | "50E329347FF306516FBD44ECD7DDE033364B7B17B65F10B6CB765191CDA4F860"
            | "26B73447B0435C1099FA25F5712A9D713E4093BBDEDF09B2CBB4A7BC5DE19CBD"
            | "DF185B557BD7FB7035E542EEDF1EFAC9AF50335EF126E36209295F5BA2494724"
            | "C02AF037093DEFD1765B70BDE4AC228B6D0F2B67744D8C1DDC4B6BD3A5C5389E"
            | "78251EE707AD2593516ED4080428957FDB3D6958BE3A1B85498AB3092C0993D2"
            | "0596A04245A563A26DD1CD919AB3159846061382F2E7B96054E5572911D43833"
            | "24921716A7EA5EB87EFCEBA1507857BC43A62CA273425A919D438E1E356E6E77"
            | "399DCDCBA59CB0DACCE7311391D6551AFCAC0258D047E88DFCE3A6EEC1017D63"
            | "5B6E08AD550DF92BCC0EF670C17C01938435167501CA83012900A178D5CF7FC8"
            | "5E5A3DA8E96C4BC6875FC4F095EB12A445ED5D44C4219771A721FFFBE1AFF5D4"
            | "5F09F6204E6024F405FF7C88D3F55A4BE878833E469483D1E8F3482FB97D934B"
            | "80581881DBCF8708223A7DD1C5E81D35259F3403C40ADF4F261C7F52C9FA52E7"
            | "8D4F214B1B5FD0589F8E9B73AD2209021BEB4F95791F8BCADCA1DC61D15A33E6"
            | "98D50F11A2DA82C4A3E66FBA4B53FF8924B2F634E6114AC0F393A9F5BB6A5FB9"
            | "99C1BA5EE4EBA5DD444A322FA46F420AEB23B96924DD6A0D4E1CC44834CD07C1"
            | "BD84B2E8D7DBFE5219DFA62FE9149A12731DFEF672160BAF236C6AB47CE7900F"
            | "C641E6C72B9F26A9AF932EECB0A9FBF761EA142950E07A35C9DD74F1E144F383"
            | "CA6D99615B0BDC05E792F13BE1E20B2EE837D85165A609F7A28A40F9C427C995"
            | "D915FA0E0F4A7E4B6D27DFFADD4E0ECA8617A8E27BBC184B737F49EFD647C5F5"
            | "82F91AC121FD281BA9F152B88788C2B696BF4DB18A7F11AAD85FAB4272F06D57"
            | "9DB47C2E838137E7E2CA13DEA07A7DE1DD5733D312EA04C623A24F463468121E"
            | "C80AB2384BBD3E6130F3293693ADC93B6054B75C6DFA666F2E25F0AF7B5E9046"
            | "EDC693D185B5C39A607666743F42EF36BCD98CC14400CFA7501D252C96AADF99"
            | "EB07E7252D30D532B4AC89BC61492026495A0F25BF6020EB90C5E84B87E14C44"
            | "3CBC776D9EAF295FE8C695BCF49976D3B7DD47D6BF652DA12EADC96055670130"
            | "16B27C9A0D4FFE219C5D097596E35A0EC6A43147342462EC5F2A48E8768CD813"
            | "72F7237CB4A3C57B1E39E62F3283EA2A5A18F1831FAD110741B3669B679F3850"
            | "32737D73EC4150B87BF7A28BC8D7743593B3427B33A92930607881886CF3066B"
            | "B2840B68932BE231DFB8310A689FEF7A639193F0EEAB21BA23C36AA45491E602"
            | "91D600B84E5F4565ADF6F993C44902566D3E77013F421C04F036A49CA54DBDF1"
            | "C6C8D8BF548819D53DFF755F95653966E591DFFA3AF139E78A310C8919E3898A"
            | "39AEF4555460A2355F8E6661E1F02F052BBB3D3AFEA42DABA1A6845AED345AF0"
            | "A648540C85A67F75DD57311EA1EE8ADF4290F90332F0A59CE765330717F61CDF"
            | "29C29C28F10F3B60EAF44C5681F0E81EF08E4A5C5C2B8C780B5F6D9921758D73"
            | "2878DA408C9AFE6A786039DF587E868561B42283FCB957A4742819082CFE9C88"
            | "F2D7A0A1583947F1CF4B046A68E3F80FAC8E56978CB0735E5D48FDBE617D369F"
            | "FA70FB6A39216A0ACF385BBC58CC0932F6E2014A2A22D86FC37D49BEEC858C2E"
            | "2DCE879564B5C9E62BA36B1F2E0D42D5E937D524206BAEBC3A33101C170E9C0E"
            | "29999A4536AED8EC0616261C88C6AC9B40E9BC3547241AFAF6A353A76E179439"
            | "16B7C5AF54B1ACF349A5C7D5176F3600652F1D90F99CEDB5C29A022A9B1C226D"
            | "B57EAE92FD4E769402E83CDB0B7BE5FB24DC4027A8ED1C7CF9CAD61045B912AB"
            | "72D72BDCE08CC492010CB028466E33752C38CA12155245FF24D27A82597EB1C4"
            | "95698B5F3685A51C1D7BE3765DEAAB747C6F323CD6BA8F5606E7EB91ABC91B3E"
            | "1FD535D5D8BAAC157A24EA9CF1CB5CE29689B648D0324B2DCCB8244490989C2E"
            | "66CC0E6AD09BF60FE4980AE10A9880343B730CEC2385C586E23CF4B7BEE6D778"
            | "9DE74B943303CA14180E3AE8A09809E2DF48989ACFE47016C661356A49507855"
            | "808ECB96742B540C143CF9728B679B5C7FB42926931D85CBAB12382B2534B85F"
            | "C24093627FC7059BDCA096A2C132094CEE14D95554E12FDF7D8DAC753717EF12"
            | "9A31F87E42989F0B1D8D735BD588E80E14EBC5DE5B2331986880B866D14507C3"
            | "3A36058E20DCBA02DBBEE3DE63425FF73FB3563D59089313313D566103F4375B"
            | "8B8162978D46713B060E6869B1A1C7A441C2666A07D57FE399C727E88FB2BEA1"
            | "2AFD5FB0E92EF5A8717AF26B0C60D076DB03BD98CCF0DAF973A3FFE083FB3B47"
            | "95EFA683A3792AC9484BBBB63AFE579C346BC3A18AA0A21E53F7D40817EB35BE"
            | "9F765A509E0EDE36DE96781648DFB6D563326AD113A5C6C886D7A1BB2E99BBD2"
            | "82EECCC856E235791500CEF235737331C93B5283D047A6FED2C90C21F6D8F931"
            | "AE691C7053A9B06E19C731F21D5A49E96D48B302D4215534822023298EADCCD7"
            | "C615B01C2DB3E8C4C5F6BF38BE68DAC7654FABF4B9491594A48DE39C447B53E3"
            | "3F20291D912F2371316325668566617D9B946A4EB4F0ABE6044437A610AB3880"
            | "7ABC30AC4CB56D7069D456C6BE84DEABFE2A6B8F9969BB35635C95C66B7236F5"
            | "F5501891513CA2934130C639707A149456977C7F1B4D1D10B7ABEF1DDE7904F7"
            | "F48B04EE4B0C2349D2898190E16BD29BB6DFA6E6FD43AD11496AE3432574EE1D"
            | "D9B5A46F0C84C1A2F929015327FAAFAF4F3E409096641D5F31372405594E9D69"
            | "E59F0D5A794DED4E47304DEC5AA3C3D410FE0D8E1CA94401C1B3666E4AAE486E"
            | "4EC95D7B9A91A852FB622F396E6919D16D30D9A9514E8A8DA325014314E6E63C"
            | "2132566AD38F435A8F6739F2B87CA8FA700F4A909630E48A9ABEDA44311C4BC2"
            | "70EAF68FB66CCCBCD716AB54A5CBF55A3698D8891938E45CD04A3DA38F2F5814"
            | "4C179C74FD58177183BA0888A47D4F92733A5569AC51A7AF9A8352FA78459B87"
            | "583B24005F311ADD5AB2EC02755B58906B35D4E08EF3772225D4F46BC1CD8CF1"
            | "602F263EB5C23CE6F4E07B86EED985984D3F40B047AC1193A00EAB19C32579A7"
            | "2E4C8EDD41B15D6F827E7822491C6E4997C25AFCB9D8425E6A4EA3425319DC73"
            | "30798763814F624C5B7F903AE977E0F814FBFB6780630C12F02B02A6EB3BA077"
            | "F03C8531A0BF4C0823503B94335218B06302630196D1F36E2E73F57848F76CD3"
            | "795CAA4D0B757B29A95D306F5B84C7CE23E57851642D4C2C3F056637C1603CA3"
            | "B54C1AABC68F68D5E589E4068ABF47CA452E5A25003F6BA86515D50FA169B8D0"
            | "7BAD7E9C930900665C88B7666ED6CD37F753CC899B8CF323CECF511AA19C9878"
            | "D20842A4B3C08F9663C788785BBBEEE7E7094BA36F8BC9C663E463B9A30B5ACC"
            | "2B369A209AFA2C1E767EF9A53A3BC321760E98938312A797969E6489E75EFC71"
            | "7AF379616501F252EAD894F4895D45C0E1539D779F16C310B0B1F42D6385B9C7"
            | "87B8E0E246CAA4784F24688D34A9C55B7D1DB4539EEA5EFBE6945A7BC3BE0502"
            | "18E10E442106285671D6735DF0F2F4B21CF637FC5D560A5AFCCEA13BABB81AFF"
            | "48FB70B458F0548185DA66FC27A5168500FE53033B54C9E95E3BE373C0112527"
            | "E83FC628B233D44595D49F43623A7C669DC6F62CC7EB61AB128FF896524E9D95"
            | "8CECE85E86A8DF49E7D2901B1F5965C1A6CDFFEF027FA4DDE87C8BBA94571D02"
            | "DD0873C80E46A8D21E17E32971684EBC16946322DF27797C6CC138200F5E345E"
            | "C8E20CC4716E3D870CF841CA630B465A7D4527D088E49BC56E6AADAB47856865"
            | "D0653028DDDB3B4FDAC2D3A73062CD0CFD814CE12318231C64B461D1A738F4EB"
            | "81AB2C06CD1BE081CF6EC3BE153FCF4C20D7F60F16AD7EE439B49B1E15DADB90"
            | "FCF4533FDDA519A3A4D607D54A493B3DF1AF19AD3D7D828899E94A1E383ACC29"
            | "A3DA2BF08C0AC22EC758ADB94DAF89736440F7CEBAC06B2DA56B0287BC0E59C0"
            | "1AD0688FAE69F08BBEF0558875BD1B569C084AB1A406FC5F0F4852FEBDA9FD31"
            | "22473DC6FD412A5820FFB92B72A734819CC9E0849BC79D5B690A2A624C29464E"
            | "3A95BF914A64849FAFCDA99C7A74BA19125BFAEAB41EA775F163D26A0680C374"
            | "92A2D40CB239688BA92865FC622161B804101C3917377A0565F6CDDFD9DEF164"
            | "CC2E5225AFC6A85EDA2BF78A705E87A16DA62F405A4548C592C117E13BDCA0D4"
            | "7AF0647D0A7606C10ABE493C79D7DFFC6DC71CFFC83AA887C1826EBFAD53C599"
            | "30CD72A16C97019702EEC27FBD3702BA39B7DC95F361B7D1ED97F93B22255C0E"
            | "415301ECEDD4102E44F4E691EB1ABC088D81BC45FD9F449681AA7A3C9E8B85F4"
            | "36730EBE36297FE9A922759C2EE80FF321FE3EC3F54C1A64FD50A57CD920C52F"
            | "45F0085B5F436123C39AD75EA5D26F3E03B8401E5EEFED3B378DE25F05C674CA"
            | "7780C8C6ED66BC6C74F6CC535B874D0BAC1B7AC9E0B8EEBFC38E3791034F7204"
            | "2EBB1547B68A765D876BF4C6D3B63355BF0A41516BF156B752D3EAFAB4421889"
            | "67E07BFE526133C0F65453C1FCD1B2A755931876793AB9C51CC7117831426DF8"
            | "6AF50C478F8C44F2505CDDBCA041D293CD7F10E0DD46574E6E31E9FAAF001803"
            | "97736D5675848FD3CFDDA54BE825D3A7193D2516704A7F4B78F3186AB23BCAD8"
            | "02E2B1FE2CB022775976F6F5616EA2A9104A276C2064E79DC579CA1D90BF4B81"
            | "88467D467CF926353A0A84A25ED053588BF62B8C1593DCD19B6F5B4F38AFD789"
            | "D896B4C55E620BF8FB239EF7133737CD757C59FEB4B3AB9E88C0FB32B88DC3D4"
            | "11F4F96F83CD8F0BEFAA500937512FDACD67442B3924D7140F6C9B9E4BB640AF"
            | "84137017BBE4B6718CE17FA101A9EBC76DEA00C06087AFF4CE1F6FF3C1FE676B"
    ) {
        return Err("unrecognized pilot package".into());
    }
    let mut log = File::create_new("p1.txt").map_err(|e| e.to_string())?;
    let frames = File::create_new("p1.rgb").map_err(|e| e.to_string())?;
    writeln!(log, "PLAN {digest} {text}").unwrap();
    if counter != 0 {
        writeln!(log, "EXPERIMENT compare-nil {counter}").unwrap();
    }
    COUNTER.with(|c| c.set((counter, 0)));
    if let Some(k)=probe {writeln!(log,"EXPERIMENT {k}").unwrap();}
    // The explicit prefix only seeds the hash-bound Windows replay.
    // Never reuse an existing save directory or read a user's live saves.
    if resume_trial {
        if digest != "F0BE5932C19111DBAA346515159DC4C7CD7FB017A3CEF00EC5A9121491968528" { return Err("wrong playtest snapshot".into()); }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
            .join("Phase28/reload-fixture").join(&digest);
        let root = Path::new("Saves");
        std::fs::create_dir(root).map_err(|e| e.to_string())?;
        for (name, sha) in [
            ("com.glu.thousand/Documents/hs.dat", "5486ba169157d4737a8c849393e90edae39153e4b2ba4fc9d7be3219da1522f8"),
            ("com.glu.thousand/Documents/prefs.dat", "67622cf20d86b5963c0cb346f335868dca00e61b887f238ff7f1b367627d5723"),
            ("com.glu.thousand/Documents/saveData.dat", "0a5b44fd58691312a149caa15576a9b3cd1898b74e7cc0fe3cf4e626f121fc5e"),
            ("com.glu.thousand/Documents/savegame.dat", "3aad07fe3fcbccd57556e26c5c07e356767165ae495ba8ccc33f0123563e8d5a"),
            ("com.glu.thousand/Documents/update1.dat", "3c9812221cf5d34bae0c37dc3987298e9df071427d2460dc71d9fdb8d6a6c908"),
            ("com.glu.thousand/Documents/user_0_0_1.dat", "942cb7890bc0cc3be6638ebe42cc18b4413cf5bda5bbee0196e4e42ea8fce26b"),
            ("com.glu.thousand/Library/Preferences/com.glu.thousand.plist", "9261ecceda608ef174256e5fdc774c1e6e3dcf533409c1bc393d490d01c713f1"),
        ] {
            let data = std::fs::read(source.join(name)).map_err(|e| e.to_string())?;
            if format!("{:x}", Sha256::digest(&data)) != sha { return Err("changed snapshot".into()); }
            let dest = root.join(name);
            std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
            File::create_new(dest).and_then(|mut f| f.write_all(&data)).map_err(|e| e.to_string())?;
        }
        writeln!(log,"FIXTURE resume32 verified").unwrap();
    } else if seed && !live && digest=="43ACB62251FA253BBC03FAFDC04282887B096DA8FB36E827780E663860A84942" {
        let name="com.silvertree.cordy/Library/Preferences/com.silvertree.cordy.plist";
        let sha="e5ffedd8878803a295759f4bb56982871cad554774c580fede6366b182a257ca";
        let src=Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
            .join("Phase28/reload-fixture").join(&digest).join(name);
        let bytes=std::fs::read(src).map_err(|e|e.to_string())?;
        if format!("{:x}",Sha256::digest(&bytes))!=sha {return Err("changed Cordy playtest state".into());}
        let root=Path::new("Saves");
        std::fs::create_dir(root).map_err(|e|e.to_string())?;
        let dest=root.join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e|e.to_string())?;
        File::create_new(dest).and_then(|mut f|f.write_all(&bytes)).map_err(|e|e.to_string())?;
        writeln!(log,"FIXTURE {name} {sha}").unwrap();
    } else if seed && digest == LEVEL_PACKAGE {
        stage_level_save(Path::new("Saves"), &digest, &level_fixture())?;
        writeln!(log, "FIXTURE {LEVEL_PATH} {LEVEL_HASH}").unwrap();
    } else if reload && !live && digest == "9EC9DB2AB616729763F2568A6B70CC859D9BFA1A7AF410B368D053D90AE73209" {
        let name = "com.topfreegames.bikeracepaid/Documents/abtest.plist";
        let (folder,sha) = if before_level {
            ("before-level","ad25b2faa70225afd471617974ee96328098d2b18c80361cd93cf00909bc0de0")
        } else {
            ("after-shots","2beffda16e3a04bc8dd80c2206a8228a5ec7224ff97cf0cbb87af22305edcea2")
        };
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
            .join("Phase28/reload-fixture").join(folder).join(&digest).join(name);
        let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
        if format!("{:x}", Sha256::digest(&bytes)) != sha {return Err("save changed".into());}
        let root = Path::new("Saves");
        std::fs::create_dir(root).map_err(|e| e.to_string())?;
        let dest = root.join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
        File::create_new(dest).and_then(|mut f| f.write_all(&bytes)).map_err(|e| e.to_string())?;
        writeln!(log, "FIXTURE {name} {sha}").unwrap();
    } else if before_level {
        return Err("wrong test fixture package".into());
    } else if reload {
        if digest != "9DB47C2E838137E7E2CA13DEA07A7DE1DD5733D312EA04C623A24F463468121E" {return Err("wrong reload package".into());}
        let dir = Path::new("Saves");
        std::fs::create_dir(dir).map_err(|e| e.to_string())?;
        for (name, sha) in [
            ("com.xmgstudio.cannoncadets/Documents/playerPlanets.plist", "c7e6590494db52e373a7a53b6a628985b5398d9732840562ca3c19cc7bf0d372"),
            ("com.xmgstudio.cannoncadets/Documents/levels01.plist", "e71661fb5d9d1754aa21c0fb574fe1cfafaeafcf35578a5f98a4cdf193ef6aa1"),
            ("com.xmgstudio.cannoncadets/Documents/products.plist", "9261ecceda608ef174256e5fdc774c1e6e3dcf533409c1bc393d490d01c713f1"),
            ("com.xmgstudio.cannoncadets/Library/Preferences/com.xmgstudio.cannoncadets.plist", "9261ecceda608ef174256e5fdc774c1e6e3dcf533409c1bc393d490d01c713f1"),
        ] {
            let src = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
                .join("Phase28/reload-fixture/after-shots").join(&digest).join(name);
            let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
            if format!("{:x}", Sha256::digest(&bytes)) != sha {return Err("save changed".into());}
            let dest = dir.join(name);
            std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
            File::create_new(dest).and_then(|mut f| f.write_all(&bytes)).map_err(|e| e.to_string())?;
            writeln!(log, "FIXTURE {name} {sha}").unwrap();
        }
    } else if seed && digest == "004F7E314102D338167E17FD9199E87FEBF21C56C96150FB8F225A8046775681" {
        let dir = Path::new("Saves");
        let name = "com.miniclip.Fragger/Documents/config.dat";
        let sha = "5184b646234c6f49cf9ec027cfb1a8c0fea954a81ffe22cf9f4a77d352079db4";
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
            .join("Phase28/reload-fixture").join(&digest).join(name);
        let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
        if format!("{:x}", Sha256::digest(&bytes)) != sha {
            return Err("changed test configuration".into());
        }
        std::fs::create_dir(dir).map_err(|e| e.to_string())?;
        let dest = dir.join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
        File::create_new(dest).and_then(|mut f| f.write_all(&bytes)).map_err(|e| e.to_string())?;
        writeln!(log, "FIXTURE {name} {sha}").unwrap();
    } else if seed && digest == "9DB47C2E838137E7E2CA13DEA07A7DE1DD5733D312EA04C623A24F463468121E" {
        let dir = Path::new("Saves");
        let name = "com.xmgstudio.cannoncadets/Documents/playerPlanets.plist";
        let sha = "9806d9aa61a0a6571dc591c74a6c52ab8e137a697db326b9214546a5922f0bc6";
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
            .join("Phase28/reload-fixture").join(&digest).join(name);
        let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
        if format!("{:x}", Sha256::digest(&bytes)) != sha {
            return Err("changed local level list".into());
        }
        std::fs::create_dir(dir).map_err(|e| e.to_string())?;
        let dest = dir.join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
        File::create_new(dest).and_then(|mut f| f.write_all(&bytes)).map_err(|e| e.to_string())?;
        writeln!(log, "FIXTURE {name} {sha}").unwrap();
    } else if seed && digest == "99C1BA5EE4EBA5DD444A322FA46F420AEB23B96924DD6A0D4E1CC44834CD07C1" {
        let dir = Path::new("Saves");
        let name = "com.chillingo.contrejourhd/Library/Preferences/com.chillingo.contrejourhd.plist";
        let sha = "31dc7ef5caa4c6e6197d71aad03bce2cbc0550035528efa870f0c20b128b6c33";
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
            .join("Phase28/reload-fixture").join(&digest).join(name);
        let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
        if format!("{:x}", Sha256::digest(&bytes)) != sha {
            return Err("changed local level list".into());
        }
        std::fs::create_dir(dir).map_err(|e| e.to_string())?;
        let dest = dir.join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
        File::create_new(dest).and_then(|mut f| f.write_all(&bytes)).map_err(|e| e.to_string())?;
        writeln!(log, "FIXTURE {name} {sha}").unwrap();
    } else if seed && digest == "2B74437531EE2A064D2840CC58D4C20A7E89AB34EDCCCF520B6E97809D75BC65" {
        let dir = Path::new("Saves");
        let name = "com.crescentmoongames.gears/Library/Preferences/com.crescentmoongames.gears.plist";
        let sha = "b8b7209cff8ffbd64dc3015271ff9a4a321d3901a28c2f71b177d373dac4234c";
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap()
            .join("Phase28/reload-fixture").join(&digest).join(name);
        let bytes = std::fs::read(src).map_err(|e| e.to_string())?;
        if format!("{:x}", Sha256::digest(&bytes)) != sha {
            return Err("changed local level list".into());
        }
        std::fs::create_dir(dir).map_err(|e| e.to_string())?;
        let dest = dir.join(name);
        std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
        File::create_new(dest).and_then(|mut f| f.write_all(&bytes)).map_err(|e| e.to_string())?;
        writeln!(log, "FIXTURE {name} {sha}").unwrap();
    } else if seed && digest != "298BC155633D48DD2CE1E5B38BF4B12F4A2758D71460B6BC504253A55582036B" { return Err("wrong save fixture".into()); }
    if digest == "298BC155633D48DD2CE1E5B38BF4B12F4A2758D71460B6BC504253A55582036B"
        && seed
    {
        let dir = Path::new("Saves");
        std::fs::create_dir(dir).map_err(|e| e.to_string())?;
        for (name, bytes, sha) in [
            ("com.wandake.robokilliphone/Documents/Evan_gridarray.plist", include_bytes!("../../reload-fixture/com.wandake.robokilliphone/Documents/Evan_gridarray.plist").as_slice(), "135c2c11459e9ee2a18248d9dcc18df62e5068f4fe5ff2629a59e565c51ca038"),
            ("com.wandake.robokilliphone/Documents/Evan_griddata.plist", include_bytes!("../../reload-fixture/com.wandake.robokilliphone/Documents/Evan_griddata.plist").as_slice(), "d6a1d46db65b0333140222730299d527dbd9f9d2403253273917c6f555ceb16c"),
            ("com.wandake.robokilliphone/Documents/Evan_spawnpoints.plist", include_bytes!("../../reload-fixture/com.wandake.robokilliphone/Documents/Evan_spawnpoints.plist").as_slice(), "b10ef58884aa111a5f9acae890be4f18fd285289759e8312ecec5d92101f0c4b"),
            ("com.wandake.robokilliphone/Library/Preferences/com.wandake.robokilliphone.plist", include_bytes!("../../reload-fixture/com.wandake.robokilliphone/Library/Preferences/com.wandake.robokilliphone.plist").as_slice(), "855ab638aaee38040123e4d2308387c5f94386d07657e6aa340a269e64d948d9"),
        ] {
            if format!("{:x}", Sha256::digest(bytes)) != sha {
                return Err("changed reload fixture".into());
            }
            let dest = dir.join(name);
            std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
            File::create_new(dest).and_then(|mut f| f.write_all(bytes)).map_err(|e| e.to_string())?;
            writeln!(log, "FIXTURE {name} {sha}").unwrap();
        }
    }
    if live && !queue.is_empty() { return Err("Live keys require an empty replay".into()); }
    BODY_TRIAL.with(|v| v.set(digest == "821515757D394C78A542DC97D582E8F80A4B891AF2989D199ED235A553908912"));
    let (scene, materials, queue_trial) = replay_trials(probe);
    CORDY_LOCAL.with(|x| x.set(scene && digest == "43ACB62251FA253BBC03FAFDC04282887B096DA8FB36E827780E663860A84942"));
    BOUNCE_AUDIO.with(|x| x.set(queue_trial && live && digest == "CB7D8ECAE633F20D33627ABF712CD83C144B4C78F5B3AA247166E29BE7A2E7B4"));
    crate::pilot_keys::setup(&digest,live || watch);
    ART28.with(|x| x.set(false));
    ART_TRIAL.with(|x| x.set(materials && (!scene || cordy_local())));
    writeln!(log, "REPLAY_TRIALS scene={} materials={} queue={}",
        cordy_local(), ART_TRIAL.with(|x| x.get()), bounce_audio()).unwrap();
    let clock = Instant::now();
    // Long scripted comparisons also need evidence when the guest stops
    // presenting. Keep full boundary capture limited to the live probes.
    if !live && (end >= 60000 || probe == Some("homeReturn")) {
        load_trace::start(clock, end);
    } else if live && load_trace::selected(&digest) {
        if digest.starts_with("58EF443F") { load_trace::ARMED.store(true, std::sync::atomic::Ordering::Relaxed); }
        load_trace::start(clock, end);
    }
    if live || watch { crate::marks::start(clock,&digest,live,end).map_err(|e|e.to_string())?; }
    STATE.with(|s| {
        s.replace(Some(Pilot {
            scripted: !live,
            tablet: digest == "A13DED20BF73AFD6D6017F8A1CA62F167CA329EDCF4CF00E47F7E502CF865D04",
            device_notice: digest == "F026F62B0820BFDCBC5CDD75B41C347CE2F04819D0A0EBCED677408F583B8492",
            tutorial_route: digest == "8CECE85E86A8DF49E7D2901B1F5965C1A6CDFFEF027FA4DDE87C8BBA94571D02",
            world_choice: digest == "0596A04245A563A26DD1CD919AB3159846061382F2E7B96054E5572911D43833",
            opening: end == 9000,
            edge: (digest == "EDC693D185B5C39A607666743F42EF36BCD98CC14400CFA7501D252C96AADF99").then_some((0,false)),
            tilt: None,
            motion_logged: 0,
            review_index: 0,
            briefing: (digest == "298BC155633D48DD2CE1E5B38BF4B12F4A2758D71460B6BC504253A55582036B").then_some(0),
            quit_sent: false,
            adaptive: reserve || !live && queue.iter().any(|e| e.1 == 'G' && e.2 >= 10.0),
            start: clock,
            end,
            next: 0,
            layer_samples: 0,
            count: 0,
            presents: PresentTimes::default(),
            queue,
            log,
            frames,
        }))
    });
    Ok(())
}
// Replay-only response to the exact informational prompt recorded during
// calibration. Never select a link, permission, or arbitrary default.
fn matches_news(title: &str, message: &str, buttons: &[String]) -> bool {
    title == "WHAT'S NEW!"
        && message == "- New Music!\n- Updated Menu for Content updates\n- Additional Game Modes Coming Soon!"
        && buttons == ["OK", "Learn More"]
}

fn informational_device_warning(title: &str, message: &str, buttons: &[String]) -> bool {
    title == "Unsupported"
        && message == "This device is no longer actively supported and you may encounter some problems playing this game"
        && buttons == ["OK"]
}

#[test]
fn phase28_no_other_alerts_match_single_device_notice() {
    let warning = "This device is no longer actively supported and you may encounter some problems playing this game";
    assert!(informational_device_warning("Unsupported", warning, &["OK".into()]));
    assert!(!informational_device_warning("Unsupported", "", &["OK".into()]));
    assert!(!informational_device_warning("Unsupported", warning, &["OK".into(), "Buy".into()]));
    assert!(!informational_device_warning("Terms", warning, &["OK".into()]));
}

fn informational_arcade_instructions(title: &str, message: &str, buttons: &[String]) -> bool {
    title == "The Reset Challenge"
        && message == "In Arcade Mode you have limited resets before it's Game Over. There's no time limit, so you can consider your moves carefully. Progress well and you'll earn extra lives. Good luck!"
        && buttons == ["OK"]
}

#[test]
fn phase28_arcade_instructions_never_accept_a_reset_decision() {
    assert!(!informational_arcade_instructions("The Reset Challenge", "Reset progress?", &["OK".into()]));
    assert!(!informational_arcade_instructions("The Reset Challenge", "", &["OK".into(), "Cancel".into()]));
}

// Replay-only acknowledgement. The guest has already reported a failure.
// No retry, account action, or synthetic online result.
fn scoring_unavailable(title: &str, message: &str, buttons: &[String]) -> bool {
    title == "Online Scoring Error\r"
        && message == "An error occured while trying to connect to the online scoring servers. Please try again later.\r"
        && buttons == ["Okay\r"]
}

#[test]
fn scoring_notice_rejects_decisions() {
    let title = "Online Scoring Error\r";
    let message = "An error occured while trying to connect to the online scoring servers. Please try again later.\r";
    assert!(scoring_unavailable(title, message, &["Okay\r".into()]));
    assert!(!scoring_unavailable(title, message, &["Retry".into()]));
    assert!(!scoring_unavailable(title, "Log in?", &["Okay\r".into()]));
    assert!(!scoring_unavailable(title, message, &["Okay\r".into(), "Cancel".into()]));
}

pub fn acknowledge_news(title: &str, message: &str, buttons: &[String]) -> bool {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(p) = state.as_mut() else { return false };
        let now = p.start.elapsed().as_millis() as u64;
        if !matches!(p.queue.front(), Some((until, 'A', x, y)) if now <= *until && *x == 0.0 && *y == 0.0)
            || p.quit_sent || !(matches_news(title, message, buttons)
                || scoring_unavailable(title, message, buttons)
                || (p.device_notice && (informational_device_warning(title, message, buttons)
                    || informational_arcade_instructions(title, message, buttons)))
                || (p.world_choice && is_world_prompt(title, message, buttons)))
        {
            return false;
        }
        p.queue.pop_front();
        let choice = if scoring_unavailable(title, message, buttons) { "offline scoring notice OK" } else if p.world_choice { "world Flat" } else if p.device_notice && title == "The Reset Challenge" { "arcade instructions OK" } else if p.device_notice { "device notice OK" } else { "news OK" };
        writeln!(p.log, "ALERT {now} {choice}").unwrap();
        true
    })
}

#[test]
fn phase9_alert_replay_requires_exact_informational_choices() {
    let msg = "- New Music!\n- Updated Menu for Content updates\n- Additional Game Modes Coming Soon!";
    let buttons = ["OK".to_owned(), "Learn More".to_owned()];
    assert!(matches_news("WHAT'S NEW!", msg, &buttons));
    assert!(!matches_news("WHAT'S NEW!", "Reset?", &buttons));
    assert!(!matches_news("WHAT'S NEW!", msg, &buttons[..1]));
    assert!(!acknowledge_news("WHAT'S NEW!", msg, &buttons));
}

fn replay_finger(op: char) -> FingerId {
    if matches!(op, 'B' | 'F') { FingerId::Touch(-10) } else { FingerId::Mouse }
}

fn pause_menu(title: &str, message: &str, buttons: &[String]) -> bool {
    title == "PAUSED" && message.is_empty()
        && buttons == ["Resume", "Exit to Menu", "Exit to OpenFeint"]
}

// A specific, requested test of in-game return to menu. Do not reply to
// unrelated prompts or select a network option.
fn tutorial_offer(title: &str, message: &str, buttons: &[String]) -> bool {
    title == "TUTORIAL"
        && message == "This is the first time you've played Scribblenauts Remix, would you like to play the tutorial now? If you decline, the tutorial can always be accessed from the main menu."
        && buttons == ["No thanks!", "Play Tutorial!"]
}

#[test]
fn tutorial_offer_requires_both_choices_in_order() {
    let body = "This is the first time you've played Scribblenauts Remix, would you like to play the tutorial now? If you decline, the tutorial can always be accessed from the main menu.";
    let mut buttons = ["No thanks!".into(), "Play Tutorial!".into()];
    assert!(tutorial_offer("TUTORIAL", body, &buttons));
    assert!(!tutorial_offer("TUTORIAL", "Continue online?", &buttons));
    buttons.swap(0, 1);
    assert!(!tutorial_offer("TUTORIAL", body, &buttons));
}

pub fn replay_menu(title: &str, message: &str, buttons: &[String]) -> bool {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(p) = state.as_mut() else { return false };
        let now = p.start.elapsed().as_millis() as u64;
        // Explicit package-bound second-button tutorial action in a test only.
        if p.scripted && p.tutorial_route && !p.quit_sent
            && matches!(p.queue.front(), Some((until, 'A', x, y)) if now <= *until && *x == 1.0 && *y == 0.0)
            && tutorial_offer(title, message, buttons)
        {
            p.queue.pop_front();
            writeln!(p.log, "ALERT {now} tutorial").unwrap();
            return true;
        }
        if !matches!(p.queue.front(), Some((until, 'P', x, y)) if now <= *until && *x == 0.0 && *y == 0.0)
            || p.quit_sent || !pause_menu(title, message, buttons)
        {
            return false;
        }
        p.queue.pop_front();
        writeln!(p.log, "ALERT {now} pause menu").unwrap();
        true
    })
}

#[test]
fn phase10_bounded_second_contact() {
    let (_,q) = plan("2000;1,D,30,30;2,B,10,20;3,M,20,30;3,M,10,40;4,F,10,40;5,U,20,30").unwrap();
    assert_eq!(q[3], (3,'Q',10.,40.));
    assert!(plan("2000;1,D,30,30;2,B,10,20;3,M,20,30;3,M,10,40;3,M,50,50;4,F,10,40;5,U,20,30").is_err());
    assert!(plan("2000;1,D,30,30;2,B,10,20;3,M,20,30;4,F,10,20;5,U,20,30").is_ok());
    assert!(replay_finger('B') != replay_finger('D'));
    assert!(replay_finger('B') == replay_finger('F'));
    assert!(replay_finger('D') == replay_finger('M'));
    for invalid in ["2000;1,B,0,1", "2000;1,D,30,30;2,B,10,20;3,U,30,30",
                    "2000;1,D,30,30;2,F,10,20;3,U,30,30"] {
        assert!(plan(invalid).is_err());
    }
}

#[test]
fn phase10_only_explicit_pause_menu() {
    let mut choices = ["Resume".into(), "Exit to Menu".into(), "Exit to OpenFeint".into()];
    assert!(pause_menu("PAUSED", "", &choices));
    assert!(!replay_menu("PAUSED", "", &choices));
    assert!(!pause_menu("PAUSED", "Confirm?", &choices));
    choices.swap(1, 2);
    assert!(!pause_menu("PAUSED", "", &choices));
}

// A modal host dialog would prevent the scripted deadline from being polled.
pub fn blocked_by_prompt() -> bool {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(p) = state.as_mut() else { return false };
        if !p.scripted { return false; }
        writeln!(p.log, "BLOCKED {} unexpected-prompt", p.start.elapsed().as_millis()).unwrap();
        p.end = 0;
        true
    })
}

// Scripted Windows tests may stop polling input during startup or exit.
// At the regular guest boundary, keep five seconds for outstanding work,
// then report a failed route instead of waiting for the outer process limit.
pub fn stalled_script(pc: u32, lr: u32, tid: usize) -> bool {
    STATE.with(|state| {
        let Ok(mut slot) = state.try_borrow_mut() else { return false };
        let Some(p) = slot.as_mut() else { return false };
        if !p.scripted || p.end == 0 || p.start.elapsed().as_millis() < p.end as u128 + 5000 {
            return false;
        }
        let _ = writeln!(p.log, "STALLED tid={tid} pc={pc:#x} lr={lr:#x} pending={} quit={}", p.queue.len(), p.quit_sent);
        QUANTA.with(|q| {
            let q = q.borrow();
            let mut hot: Vec<_> = q.iter().collect();
            hot.sort_unstable_by_key(|(_, hits)| std::cmp::Reverse(**hits));
            for (addr,hits) in hot.into_iter().take(6) {
                let _ = writeln!(p.log, "HOT {addr:#x} {hits}");
            }
        });
        true
    })
}

pub fn poll(input: Option<Event>, size: (u32, u32)) -> Option<Event> {
    poll_at(input, size, None)
}
fn poll_at(input: Option<Event>, size: (u32, u32), test_time: Option<u64>) -> Option<Event> {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(p) = state.as_mut() else {
            return input;
        };
        let now = test_time.unwrap_or_else(|| p.start.elapsed().as_millis() as u64);
        if let Some(e) = &input {
            let (op, map) = match e {
                Event::TouchesDown(m) => ('D', m),
                Event::TouchesMove(m) => ('M', m),
                Event::TouchesUp(m) => ('U', m),
                _ => return input,
            };
            if op=='D' { load_trace::begin_touch(); }
            if op=='D' { interrupt(p,now); }
            for (finger, (x, y)) in map {
                writeln!(p.log, "LIVE {now} {op} {x} {y} {finger:?}").unwrap()
            }
            return input;
        }
        // A termination callback can reenter its run loop. Issue this
        // synthetic event once, while passing real host events above.
        if p.quit_sent {
            return None;
        }
        if now >= p.end {
            writeln!(p.log, "END {now} {}", p.queue.len()).unwrap();
            p.quit_sent = true;
            // Only the planned end of a completed route can exercise Home.
            // Missed landmarks, late inputs and real window closes stay Quit.
            if p.end != 0 && probe("homeReturn") && p.queue.is_empty() {
                writeln!(p.log, "HOME {now}").unwrap();
                return Some(Event::HomeButton);
            }
            return Some(Event::Quit);
        }
        let &(at, op, x, y) = p.queue.front()?;
        if op == 'G' {
            if now + (p.queue.back().unwrap().0 - at) >= p.end {
                writeln!(p.log,"MISS {now} landmark").unwrap();
                p.quit_sent = true;
                return Some(Event::Quit);
            }
            return None;
        }
        if now < at || matches!(op, 'A' | 'P') {
            return None;
        }
        // A synchronous load can block delivery of finger-up. Preserve
        // the gesture and delay all later inputs together. Allow isolated
        // short taps and landmark routes only. Never extend the cap.
        if probe("homeReturn") && retime_tap_after_load(&mut p.queue, now, p.end) {
            writeln!(p.log, "RETIME {now} {at}").unwrap();
            return None;
        }
        if (p.adaptive || p.queue.get(1).is_some_and(|e| e.1 == 'U' && e.0 - at <= 250))
            && op == 'D' && now.saturating_sub(at) > 250 && now.saturating_sub(at) <= 6000
            && now + (p.queue.back().unwrap().0 - at) + 1500 < p.end
            && probe("homeReturn") && p.queue.get(1).is_some_and(|e| matches!(e.1, 'M' | 'U'))
        {
            for e in &mut p.queue { e.0 += now - at + 300; }
            writeln!(p.log, "RETIME {now} {at}").unwrap();
            return None;
        }
        if now.saturating_sub(at) > 250 && ((p.adaptive && recover_release(&mut p.queue, now, p.end))
            || (probe("homeReturn") && recover_menu_tap(&mut p.queue, now, p.end))) {
            writeln!(p.log, "RESCHEDULE {now} {at}").unwrap();
            return None;
        }
        if now.saturating_sub(at) > 250 {
            writeln!(p.log, "LATE {now} {at}").unwrap();
            p.quit_sent = true;
            return Some(Event::Quit);
        }
        let expected = if p.tablet { (768, 1024) } else { (320, 480) };
        if size != expected {
            writeln!(p.log, "SIZE {size:?}").unwrap();
            p.quit_sent = true;
            return Some(Event::Quit);
        }
        let (x,y) = if p.tablet {
            (x * 768.0 / 320.0, y * 1024.0 / 480.0)
        } else {
            (x,y)
        };
        p.queue.pop_front();
        // Keep the original load allowance until the last input actually
        // goes out. Shorten only the observation tail, never the route.
        if p.adaptive && p.queue.is_empty() { p.end = p.end.min(now + 1500); }
        writeln!(p.log, "SEND {now} {op} {x} {y} {at}").unwrap();
        if op == 'L' {
            // Bounded normalized stick positions use the ordinary tilt model.
            p.tilt = Some(((x - 100.0) / 100.0, (y - 100.0) / 100.0));
            p.motion_logged = 0;
            return None;
        }
        let finger = if crate::marks::visible() && !matches!(op, 'B' | 'F') { FingerId::Touch(-11) } else {replay_finger(op)};
        let mut m = HashMap::from([(finger, (x, y))]);
        if op == 'M' {
            if let Some(&(when,'Q',sx,sy)) = p.queue.front() {
                assert_eq!(when, at);
                p.queue.pop_front();
                let point = if p.tablet { (sx * 768.0 / 320.0, sy * 1024.0 / 480.0) } else { (sx,sy) };
                m.insert(replay_finger('B'), point);
                writeln!(p.log, "SEND {now} M {} {} {at} second",point.0,point.1).unwrap();
            }
        }
        Some(match op {
            'D' | 'B' => Event::TouchesDown(m),
            'M' => Event::TouchesMove(m),
            'E' | 'v' | 'a' | 'n' => {
                Event::TextInput(crate::window::TextInputEvent::Text(op.to_string()))
            }
            'T' => Event::TextInput(crate::window::TextInputEvent::Text("Evan".into())),
            'R' => Event::TextInput(crate::window::TextInputEvent::Return),
            _ => Event::TouchesUp(m),
        })
    })
}
pub fn returned() {
    STATE.with(|s| {
        if let Some(p) = s.borrow_mut().as_mut() {
            writeln!(p.log, "RETURN {}", p.start.elapsed().as_millis()).unwrap()
        }
    })
}
// Inspect matched guest and final images without persisting whole gameplay sessions.
// Compare what a guest submits with what reaches the game viewport. Sample
// existing RGBA buffers only, without extra readbacks, screenshots or GPU work.
use crate::frameworks::opengles::layer_sample;
pub(crate) fn sample_layer(bytes: &[u8], w: u32, h: u32) {
    STATE.with(|s| {
        let Ok(mut state) = s.try_borrow_mut() else { return };
        let Some(p) = state.as_mut() else { return };
        let ms = p.start.elapsed().as_millis() as u64;
        if ms < p.next || p.layer_samples >= 430 { return; }
        p.layer_samples += 1;
        let (rgb, opaque) = layer_sample(bytes);
        let _ = writeln!(p.log, "LAYER {ms} {w} {h} {rgb:08x} {opaque}");
    });
}

#[test]
fn phase28_layer_samples_separate_alpha_and_color() {
    let a = layer_sample(&[8,9,10,255]);
    let b = layer_sample(&[8,9,10,0]);
    assert_eq!(a.0, b.0);
    assert_ne!(a.1, b.1);
    assert_ne!(a.0, layer_sample(&[8,9,11,255]).0);
}

pub unsafe fn edge(g: &mut dyn GLES, (x,y,w,h): (u32,u32,u32,u32), before: bool) {
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(p) = state.as_mut() else { return };
        let Some((i,pending)) = p.edge else { return };
        if pending == before || w==0 || w%2!=0 || h==0 || w>1024 || h>1536 {return}
        let times = [6100,11500,17400,23600,29000,36000];
        if i>=times.len() || p.start.elapsed().as_millis() < times[i] {return}
        let mut rgba = vec![0u8; (w*h*4) as usize];
        g.ReadPixels(x as _,y as _,w as _,h as _,gl::RGBA,gl::UNSIGNED_BYTE,rgba.as_mut_ptr().cast());
        let stage=if before {"guest"} else {"out"};
        File::create_new(format!("edge-{i}-{stage}-{w}-{h}.rgba")).unwrap().write_all(&rgba).unwrap();
        p.edge=Some((i+usize::from(!before),before));
    })
}
// Read only the presentation viewport, before the virtual cursor and Home overlay.
// Full even-width RGBA rows respect all GLES1 pack alignments without state changes.
pub unsafe fn capture(g: &mut dyn GLES, (x, y, w, h): (u32, u32, u32, u32)) {
    edge(g,(x,y,w,h),false);
    cordy_probe(g,"output",0,(x,y,w,h));
    STATE.with(|s| {
        let mut state = s.borrow_mut();
        let Some(p) = state.as_mut() else { return };
        let elapsed = p.start.elapsed();
        let now = elapsed.as_millis() as u64;
        load_trace::present(now);
        report_gap(&mut p.log, now);
        if now < p.end {
            let us = elapsed.as_micros() as u64;
            if let Some(sample) = p.presents.observe(us) {
                CALLS.with(|calls| {
                    let mut counts: Vec<_> = calls.borrow_mut().drain().collect();
                    counts.sort_unstable_by_key(|&(_, n)| std::cmp::Reverse(n));
                    counts.truncate(5);
                    writeln!(p.log, "CALLS97 {now} {counts:?}").unwrap();
                });
                CALL_COST.with(|table| {
                    let mut rows: Vec<_> = table.borrow_mut().drain().collect();
                    rows.sort_unstable_by_key(|(_, (_, ns))| std::cmp::Reverse(*ns));
                    rows.truncate(6);
                    writeln!(p.log, "HOST97_NS {now} {rows:?}").unwrap();
                });
                QUANTA.with(|q| {
                    let mut rows: Vec<_> = q.borrow_mut().drain().collect();
                    let total: u32 = rows.iter().map(|r| r.1).sum();
                    rows.sort_unstable_by_key(|&(pc,n)| (std::cmp::Reverse(n),pc));
                    rows.truncate(6);
                    writeln!(p.log, "CPU_BLOCKS {now} {total} {rows:x?}").unwrap();
                });
                let costs = COSTS.with(|c| c.take()).map(|(count, ns)| (count, ns / 1000));
                writeln!(p.log, "COST_US {now} cpu_sample_101={:?} draw={:?} upload={:?} read={:?} finish={:?}",
                    costs[0], costs[1], costs[2], costs[3], costs[4]).unwrap();
                if bounce_audio() {
                    let [queue,unit,clipped,supplied,queued,ms] = RENDER_STATS.with(|v| v.take());
                    writeln!(p.log, "MIX28 {now} queue={queue} unit={unit} clipped={clipped} supplied={supplied} queued={queued} buffer_ms={ms}").unwrap();
                }
                let (starts, callbacks, signal, peak) = crate::audio::openal::meter::report();
                let [player, queue, direct, system, zero, positive] =
                    crate::audio::openal::meter::requests();
                if [player, queue, direct, system, zero, positive].iter().any(|&n| n != 0) {
                    writeln!(p.log, "REQUESTS {now} player={player} queue={queue} direct={direct} system={system} zero_gain={zero} positive_gain={positive}").unwrap();
                }
                let rms = crate::audio::openal::meter::rms().unwrap_or(-1.0);
                let (blocks, stale) = crate::audio::openal::meter::refills();
                writeln!(p.log, "UNIT_REFILL {now} unit_blocks={blocks} drained_pending={stale}").unwrap();
                writeln!(p.log, "RMS {now} {rms:.6}").unwrap();
                writeln!(p.log, "OUTPUT {now} starts={starts} callbacks={callbacks} signal={signal} peak={peak:.5}").unwrap();
                writeln!(p.log, "PRESENT_US {} {us} {} {} {} {}", sample.start_us,
                    sample.intervals, sample.max_gap_us, sample.over_50_ms, sample.capture_us).unwrap();
            }
        }
        let scheduled = now >= p.next && p.count < if p.end==600000 {1300} else {430};
        let flash_check = (probe("depth24") || probe("depthBase")) && w <= 512 && h <= 512 && now < 70000;
        if (!scheduled && !flash_check && !crate::marks::due(now)) || w < 2 || h == 0 || w > 2048 || h > 2048 || w % 2 != 0 {
            return;
        }
        // For short launch comparisons keep each distinct presentation opportunity
        // during the first five seconds. The existing sample cap still applies.
        if scheduled { p.next = if p.opening && now < 5000 { now } else if p.end >= 108000 { now + 470 } else if p.end > 85000 { now + 260 } else { now + 200 }; }
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        g.ReadPixels(
            x as _,
            y as _,
            w as _,
            h as _,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            rgba.as_mut_ptr().cast(),
        );
        if flash_check {
            // Keep only a short spatial signature, including the exposed top edge.
            let mut grid=String::with_capacity(192);
            use std::fmt::Write as _;
            for row in 0..8 {
                for col in 0..12 {
                    let i=(((row*2+1)*h/16)*w+(col*2+1)*w/24) as usize * 4;
                    let rgb=(rgba[i]&0xe0) | ((rgba[i+1]>>3)&0x1c) | (rgba[i+2]>>6);
                    let _=write!(grid,"{rgb:02x}");
                }
            }
            let _=writeln!(p.log,"GRID {now} {grid}");
        }
        crate::marks::frame(now,w,h,&rgba);
        if !scheduled {
            p.presents.capture_us += p.start.elapsed().saturating_sub(elapsed).as_micros() as u64;
            return;
        }
        let (rgb, opaque) = layer_sample(&rgba);
        let _ = writeln!(p.log, "VIEWPORT {now} {w} {h} {rgb:08x} {opaque}");
        // Reuse this sample at native aspect for visual review. At most 20 captures.
        let review_times = [250,650,1100,1800,2600,3500,4800,6200,7800,9400,10800,13500,16900,20600,26000,35000,45000,60000,74000,88000];
        if review_times.get(p.review_index).is_some_and(|&t| now >= t) {
            while review_times.get(p.review_index).is_some_and(|&t| now >= t) {
                p.review_index += 1;
            }
            if rgba.len() <= 4 * 1024 * 1024 {
                if let Ok(mut f) = File::create_new(format!("review-{now}-{w}-{h}.rgba")) {
                    let _ = f.write_all(&rgba);
                }
            }
        }
        let mut rgb = Vec::with_capacity(160 * 120 * 3);
        // Preserve at most four already-read viewports for the text clipping check.
        if let Some(index) = p.briefing {
            let samples = [35000, 39200, 42100, 43600];
            if samples.get(index).is_some_and(|&time| now >= time) {
                let name = format!("brief-{now}-{w}-{h}.rgba");
                File::create_new(name).unwrap().write_all(&rgba).unwrap();
                p.briefing = Some(index + 1);
            }
        }
        for j in 0..120 {
            for i in 0..160 {
                let k = (((h - 1 - j * h / 120) * w + i * w / 160) * 4) as usize;
                rgb.extend_from_slice(&rgba[k..k + 3]);
            }
        }
        // An explicitly requested terminal screen cancels obsolete moves.
        // A menu loss is an observation, never evidence of a wave clear.
        if p.adaptive && matches!(p.queue.back(), Some((_, 'G', code, _)) if *code == 42.0)
            && landmark(&rgb, 42) {
            writeln!(p.log, "LOSS {now} pending={}", p.queue.len()).unwrap();
            p.queue.clear();
            p.end = p.end.min(now + 500);
        }
        if let Some(&(at,'G',code,_)) = p.queue.front() {
            if now >= at && landmark(&rgb, code as usize) && now + (p.queue.back().unwrap().0 - at) < p.end {
                p.queue.pop_front();
                for event in &mut p.queue { event.0 += now-at; }
                if p.adaptive && p.queue.is_empty() { p.end = p.end.min(now + 1500); }
                writeln!(p.log, "GATE {now} {at} {}",p.count).unwrap();
            }
        }
        p.frames.write_all(&rgb).unwrap();
        writeln!(p.log, "FRAME {now} {} {w} {h}", p.count).unwrap();
        // Report real completed captures on the output stream watched by the
        // supervisor. A stalled renderer produces no progress messages.
        if p.end == 600000 && p.count % 40 == 0 {
            let _ = writeln!(std::io::stdout().lock(), "Manual frame {} at {now} ms ({w}x{h})", p.count);
        }
        p.count += 1;
        p.presents.capture_us += p.start.elapsed().saturating_sub(elapsed).as_micros() as u64;
    })
}
// Match a sparse luminance signature of the first launch lesson, before
// the panel switches pages. Only an explicit G in the bound replay arms it.
// Test-only checkpoints tied to a known package and a specific menu or
// transition. Zero retains the original lesson-panel behavior.
// A blocking menu transition can return after finger-up was due.
// Absorb a loading pause only before an untouched sequence of simple
// taps. Preserve their spacing and the original hard stop. No fast-forward.
// Shift complete one-finger gestures as a unit after synchronous loading.
// Never restart a contact already in progress or shift keyboard/tilt input.
fn retime_tap_after_load(q: &mut VecDeque<(u64,char,f32,f32)>, now: u64, end: u64) -> bool {
    let Some(&(at,'D',_,_)) = q.front() else { return false };
    let delay = now.saturating_sub(at);
    if !(251..=20000).contains(&delay)
        || q.back().unwrap().0 + delay + 300 + 1100 >= end { return false; }
    let mut active = None;
    let mut released = None;
    for &(t, op, _, _) in q.iter() {
        match op {
            'D' if active.is_none() && released.is_none_or(|r| t >= r + 500) => active = Some(t),
            'M' if active.is_some() => (),
            'U' if active.is_some_and(|start| t <= start + 20000) => {
                active = None;
                released = Some(t);
            }
            _ => return false,
        }
    }
    if active.is_some() { return false; }
    for event in q { event.0 += delay + 300; }
    true
}

#[test]
fn loading_pause_preserves_the_rest_of_a_tap_route() {
    let (_, mut q) = plan("32000;4000,D,10,20;4160,U,10,20;8000,D,50,20;8160,U,50,20").unwrap();
    let original = q.clone();
    assert!(!retime_tap_after_load(&mut q,15000,20000));
    assert_eq!(q,original);
    assert!(retime_tap_after_load(&mut q,15000,32000));
    assert_eq!((q[0].0,q[1].0,q[2].0,q[3].0),(15300,15460,19300,19460));
    q.pop_front();
    assert!(!retime_tap_after_load(&mut q,23000,32000));
    let (_,mut drag) = plan("32000;4000,D,10,20;4100,M,11,21;4200,U,11,21").unwrap();
    assert!(retime_tap_after_load(&mut drag,15000,32000));
    assert_eq!((drag[0].0,drag[1].0,drag[2].0),(15300,15400,15500));
    drag.pop_front();
    assert!(!retime_tap_after_load(&mut drag,16000,32000));
    let (_,mut hold) = plan("41000;18000,D,45,430;23000,U,45,430;25000,D,290,26;25160,U,290,26").unwrap();
    assert!(retime_tap_after_load(&mut hold,23733,41000));
    assert_eq!((hold[0].0,hold[1].0,hold[2].0),(24033,29033,31033));
    hold.pop_front();
    assert!(!retime_tap_after_load(&mut hold,26000,41000));
    let (_,mut scores) = plan("23900;17800,D,136,345;17900,M,140,240;18010,U,142,151;20700,D,24,27;20860,U,24,27").unwrap();
    assert!(retime_tap_after_load(&mut scores,18676,23900));
    assert_eq!((scores[0].0,scores[4].0),(18976,22036));
}

// Only re-time a release followed by a separate tap.
fn recover_menu_tap(q: &mut VecDeque<(u64, char, f32, f32)>, now: u64, end: u64) -> bool {
    let Some(&(at, 'U', _, _)) = q.front() else { return false };
    let Some(&(next, 'D', _, _)) = q.get(1) else { return false };
    let delay = now.saturating_sub(at);
    if next < at + 500 || delay > 3000 || q.back().unwrap().0 + delay + 700 >= end
        || q.iter().any(|e| !matches!(e.1, 'U' | 'D' | 'G')) {
        return false;
    }
    for event in q { event.0 += delay; }
    true
}

#[test]
fn delayed_menu_release_leaves_observation_time() {
    let mut q = VecDeque::from([(8110,'U',1.,2.), (11500,'D',1.,2.), (11660,'U',1.,2.)]);
    assert!(!recover_menu_tap(&mut q,8642,12500));
    assert!(recover_menu_tap(&mut q,8642,15000));
    assert_eq!((q[0].0,q[1].0,q[2].0),(8642,12032,12192));
    q[1].1 = 'M';
    assert!(!recover_menu_tap(&mut q,9200,15000));
    let mut gated = VecDeque::from([(4660,'U',1.,2.), (29200,'D',1.,2.),
        (29360,'U',1.,2.), (29500,'G',36.,0.)]);
    assert!(recover_menu_tap(&mut gated,5223,69000));
    assert_eq!(gated[3], (30063,'G',36.,0.));
}

fn recover_release(queue: &mut VecDeque<(u64, char, f32, f32)>, now: u64, end: u64) -> bool {
    let Some(&(at, 'U', _, _)) = queue.front() else { return false };
    if !matches!(queue.get(1), Some((_, 'G', _, _))) { return false; }
    let delay = now.saturating_sub(at);
    if queue.back().unwrap().0.saturating_add(delay) >= end { return false; }
    for event in queue { event.0 += delay; }
    true
}

#[test]
fn synchronous_touch_load_preserves_intervals_and_deadline() {
    let mut q = VecDeque::from([(100, 'U', 1., 2.), (200, 'G', 14., 0.), (500, 'D', 5., 2.)]);
    assert!(!recover_release(&mut q, 5000, 5100));
    assert!(recover_release(&mut q, 5000, 6000));
    assert_eq!((q[0].0, q[1].0, q[2].0), (5000, 5100, 5400));
    q.pop_front();
    assert!(!recover_release(&mut q, 5500, 6000));
}

fn bound_landmark(digest: &str, code: f32, reserved: f32) -> bool {
    if code.fract() != 0.0 || reserved != 0.0 { return false; }
    match code as usize {
        37..=42 => digest == "BE0F4CC430A0340D8AFE60F37C52DAC4FB81384EF6E2316D97067535FA2CCCAD",
        36 => digest == "F48B04EE4B0C2349D2898190E16BD29BB6DFA6E6FD43AD11496AE3432574EE1D",
        35 => digest == "95C069C7208CD8194ABE129A921D499644DA79A47224AAEB22C22CDC44B8DF55",
        28..=29 => digest == "7AF379616501F252EAD894F4895D45C0E1539D779F16C310B0B1F42D6385B9C7",
        30..=34 => digest == "8CECE85E86A8DF49E7D2901B1F5965C1A6CDFFEF027FA4DDE87C8BBA94571D02",
        25..=27 => digest == "FCF4533FDDA519A3A4D607D54A493B3DF1AF19AD3D7D828899E94A1E383ACC29",
        21..=24 => digest == "004F7E314102D338167E17FD9199E87FEBF21C56C96150FB8F225A8046775681",
        14..=20 => digest == "A3DA2BF08C0AC22EC758ADB94DAF89736440F7CEBAC06B2DA56B0287BC0E59C0",
        10..=13 => digest == "DD0873C80E46A8D21E17E32971684EBC16946322DF27797C6CC138200F5E345E",
        0 => digest == "78251EE707AD2593516ED4080428957FDB3D6958BE3A1B85498AB3092C0993D2",
        8 | 9 => digest == "AD41A2C6AF3EB3001A0BC0DDECEEEF37CE2799343B654F2C89321F65E5A7816A",
        1 | 2 | 7 => digest == "FAADA76DE44830390A9B10604AED2CDC9A97BD06EE6045306DAAC50CC6A66C41",
        3 | 4 => digest == "9DB47C2E838137E7E2CA13DEA07A7DE1DD5733D312EA04C623A24F463468121E",
        5 | 6 => digest == "6260746D1D7DEA4E4C14136DB6F2BA6BDDA290E4201D0A27501B6B8840649E1E",
        _ => false,
    }
}
const LANDMARKS: [[i32; 48]; 6] = [
    [174, 194, 131, 171, 204, 204, 196, 193, 162, 201, 157, 158, 206, 201, 191, 191, 140, 169, 184, 168, 176, 178, 173, 163, 57, 68, 58, 64, 53, 116, 148, 151, 60, 63, 63, 62, 62, 62, 63, 64, 69, 57, 48, 48, 50, 52, 52, 52],
    [175, 183, 152, 144, 149, 146, 158, 148, 185, 199, 196, 183, 182, 199, 198, 194, 168, 179, 168, 173, 180, 180, 173, 186, 135, 111, 135, 129, 126, 132, 112, 148, 96, 79, 93, 87, 97, 95, 78, 121, 115, 127, 198, 171, 184, 179, 173, 161],
    [89, 146, 182, 105, 118, 177, 156, 95, 154, 151, 106, 70, 94, 92, 136, 105, 188, 149, 91, 65, 86, 89, 132, 137, 132, 164, 191, 68, 96, 174, 162, 180, 198, 188, 139, 164, 165, 141, 178, 181, 198, 169, 148, 135, 131, 138, 157, 173],
    [150, 145, 123, 125, 144, 148, 151, 160, 136, 107, 121, 122, 143, 154, 154, 162, 101, 99, 127, 138, 142, 156, 155, 163, 98, 87, 119, 133, 134, 136, 131, 148, 86, 77, 116, 129, 142, 141, 130, 138, 98, 97, 124, 134, 146, 150, 140, 165],
    [101, 74, 77, 79, 61, 79, 42, 8, 19, 43, 78, 114, 55, 61, 61, 9, 10, 18, 61, 66, 38, 35, 57, 9, 55, 65, 70, 83, 68, 57, 62, 10, 103, 67, 77, 56, 56, 56, 47, 12, 78, 67, 86, 81, 79, 78, 76, 14],
    [45, 33, 34, 38, 31, 36, 19, 4, 8, 19, 35, 65, 43, 27, 27, 4, 3, 7, 28, 32, 18, 16, 25, 4, 15, 43, 40, 37, 36, 53, 30, 40, 72, 69, 72, 55, 50, 73, 44, 69, 56, 53, 50, 50, 40, 59, 36, 46],
];

// Scripted capture cues from 075731. RGB means in a 4 x 3 grid.
// These control only test input timing, never emulated behavior.
const SCENES: [[i32; 36]; 4] = [[121, 131, 89, 43, 100, 120, 63, 138, 172, 116, 137, 122, 64, 118, 138, 79, 124, 99, 60, 150, 180, 42, 163, 202, 48, 171, 217, 53, 170, 218, 49, 171, 216, 49, 169, 205],
    [51, 161, 197, 67, 162, 191, 64, 166, 201, 59, 161, 184, 82, 161, 184, 97, 168, 196, 88, 170, 201, 68, 161, 194, 66, 165, 203, 89, 169, 203, 80, 167, 200, 70, 163, 192],
    [105, 109, 104, 81, 80, 76, 114, 115, 110, 125, 126, 121, 115, 123, 103, 109, 107, 101, 104, 104, 101, 113, 113, 111, 102, 97, 95, 100, 100, 100, 97, 97, 97, 103, 103, 103],
    [105, 101, 92, 98, 80, 69, 160, 115, 111, 117, 97, 102, 98, 97, 95, 85, 73, 64, 159, 114, 114, 115, 95, 123, 119, 116, 102, 102, 131, 131, 163, 115, 113, 118, 98, 121]];

// Sampled from supervised run 083926, ordered from Play to aircraft confirmation.
const FLIGHT_MENU: [[i32; 36]; 6] = [[94, 136, 179, 107, 142, 178, 82, 100, 117, 81, 94, 104, 121, 160, 200, 137, 169, 202, 131, 142, 149, 134, 134, 125, 118, 159, 201, 132, 166, 202, 133, 153, 177, 124, 152, 166], [97, 138, 179, 111, 145, 180, 75, 91, 107, 96, 107, 112, 120, 159, 200, 133, 166, 200, 132, 141, 146, 142, 142, 132, 115, 157, 199, 131, 166, 201, 135, 153, 174, 120, 145, 163], [95, 153, 211, 116, 166, 217, 118, 166, 214, 113, 156, 187, 99, 155, 211, 134, 177, 219, 152, 184, 216, 110, 158, 208, 107, 157, 210, 122, 166, 210, 122, 164, 207, 89, 145, 203], [82, 127, 172, 90, 129, 170, 74, 95, 119, 54, 78, 122, 94, 141, 188, 100, 143, 187, 96, 128, 199, 98, 126, 200, 113, 155, 199, 129, 164, 201, 134, 153, 175, 124, 151, 164], [108, 145, 166, 92, 122, 154, 90, 123, 154, 90, 125, 160, 73, 102, 134, 74, 98, 122, 78, 103, 128, 76, 105, 134, 91, 123, 158, 78, 107, 136, 79, 107, 134, 72, 105, 138], [79, 124, 170, 88, 128, 167, 131, 164, 198, 115, 158, 201, 98, 133, 159, 138, 147, 112, 134, 166, 199, 119, 158, 198, 104, 149, 194, 111, 153, 194, 133, 167, 202, 114, 156, 199]];

fn matches_scene(rgb: &[u8], target: &[i32; 36]) -> bool {
    within_scene_distance(rgb, target, 6 * 36)
}

fn within_scene_distance(rgb: &[u8], target: &[i32; 36], limit: i32) -> bool {
    if rgb.len() != 160 * 120 * 3 { return false; }
    let mut sums = [0i32; 36];
    for (i, pixel) in rgb.chunks_exact(3).enumerate() {
        let offset = (i / 6400 * 4 + (i % 160) / 40) * 3;
        for c in 0..3 { sums[offset+c] += i32::from(pixel[c]); }
    }
    sums.iter().zip(target).map(|(sum, expected)| (sum / 1600 - expected).abs()).sum::<i32>() < limit
}

#[test]
fn phase32_distinguish_menu_picker_instructions_and_play() {
    for (i, scene) in SCENES.iter().enumerate() {
        let mut rgb = vec![];
        for n in 0..19200 {
            let offset = (n / 6400 * 4 + (n % 160) / 40) * 3;
            rgb.extend(scene[offset..offset+3].iter().map(|&v| v as u8));
        }
        for j in 0..4 { assert_eq!(landmark(&rgb, 10+j), i == j); }
        assert!(!bound_landmark("unrelated", (10+i) as f32, 0.0));
        assert!(!landmark(&rgb[..42], 10+i));
    }
}

// Captured Play, campaign and loading screens. The final checkpoint
// accepts only newly drawn content after the loading transition.
const CAMPAIGN_MENU: [[i32; 36]; 3] = [[35, 72, 108, 180, 145, 87, 181, 140, 76, 52, 76, 101, 8, 73, 123, 143, 137, 74, 159, 143, 67, 7, 53, 97, 38, 60, 95, 131, 112, 59, 155, 134, 65, 34, 53, 83], [57, 70, 88, 106, 127, 148, 97, 98, 109, 58, 67, 80, 59, 72, 91, 69, 74, 77, 117, 129, 130, 70, 74, 79, 72, 71, 70, 72, 86, 103, 69, 82, 99, 47, 58, 75], [56, 68, 85, 108, 97, 72, 101, 89, 67, 48, 57, 70, 59, 72, 90, 62, 70, 68, 75, 82, 81, 52, 65, 83, 43, 54, 70, 47, 57, 61, 54, 66, 69, 47, 58, 75]];
// Input timing only. Calibrated on 052129 and 115934, cross-checked
// against 120234 and 114958. Adjacent yellow panels differ by just 22.
const ROUTE_SCREENS: [[i32;36];7] = [
    [58, 58, 58, 76, 76, 76, 122, 101, 78, 67, 67, 67, 65, 65, 65, 117, 117, 117, 127, 127, 126, 88, 88, 88, 61, 61, 61, 76, 76, 76, 146, 146, 146, 67, 67, 67],
    [11, 11, 11, 26, 26, 26, 41, 41, 41, 10, 10, 10, 27, 27, 27, 69, 69, 69, 74, 74, 74, 16, 16, 16, 11, 11, 11, 42, 42, 42, 51, 51, 51, 11, 11, 11],
    [174, 216, 221, 180, 221, 225, 175, 217, 222, 180, 221, 225, 182, 188, 103, 196, 195, 78, 192, 191, 77, 168, 186, 76, 147, 153, 118, 161, 152, 107, 139, 147, 41, 120, 136, 41],
    [174, 216, 221, 180, 221, 225, 175, 217, 222, 180, 221, 225, 178, 184, 102, 194, 193, 77, 193, 192, 78, 166, 184, 75, 147, 153, 118, 161, 152, 107, 139, 147, 41, 120, 136, 41],
    [166, 204, 184, 178, 218, 222, 176, 218, 223, 178, 215, 217, 174, 179, 171, 122, 155, 39, 147, 161, 87, 123, 148, 56, 171, 175, 175, 174, 175, 168, 163, 166, 144, 140, 147, 108],
    [181, 206, 207, 177, 205, 206, 181, 206, 207, 173, 206, 209, 168, 178, 66, 200, 200, 79, 202, 201, 81, 184, 195, 108, 130, 150, 103, 157, 149, 114, 154, 147, 114, 161, 165, 160],
    [181, 206, 207, 177, 205, 206, 181, 206, 207, 173, 206, 209, 158, 170, 71, 191, 193, 90, 189, 190, 90, 181, 193, 122, 130, 150, 104, 159, 153, 121, 157, 151, 121, 161, 165, 160]
];

#[test]
fn route_screens_distinguish_similar_prompts_and_reject_black() {
    for (i, screen) in ROUTE_SCREENS.iter().enumerate() {
        let mut rgb = Vec::new();
        for n in 0..19200 {
            let j = (n / 6400 * 4 + n % 160 / 40) * 3;
            rgb.extend(screen[j..j+3].iter().map(|v| *v as u8));
        }
        for k in 0..7 {
            assert_eq!(landmark(&rgb, 28+k), i == k);
        }
        assert!(!bound_landmark("unknown", (28+i) as f32, 0.0));
        assert!(!landmark(&vec![0;57600],28+i));
    }
}

// Windows replay landmarks only. Home, mode, map, controls, field, game over.
const WAVE_STAGES: [[i32;36];6] = [
    [114, 148, 188, 82, 103, 159, 107, 119, 139, 103, 108, 126, 40, 104, 140, 61, 120, 147, 125, 75, 48, 92, 78, 57, 35, 93, 100, 24, 82, 125, 63, 84, 81, 72, 109, 100],
    [88, 104, 150, 84, 103, 126, 79, 112, 156, 60, 85, 149, 40, 109, 125, 89, 103, 94, 42, 93, 106, 33, 91, 111, 34, 90, 135, 22, 82, 113, 46, 73, 71, 16, 73, 106],
    [93, 104, 150, 83, 95, 125, 96, 106, 138, 66, 85, 138, 60, 107, 128, 75, 78, 63, 58, 65, 49, 54, 79, 59, 47, 91, 124, 30, 77, 102, 27, 80, 100, 6, 79, 117],
    [41, 121, 165, 23, 116, 156, 29, 110, 140, 19, 101, 146, 5, 62, 93, 48, 104, 179, 35, 89, 178, 9, 61, 98, 5, 18, 42, 10, 33, 58, 10, 36, 62, 5, 18, 43],
    [25, 110, 152, 8, 109, 156, 8, 106, 153, 5, 101, 156, 3, 57, 80, 19, 64, 86, 1, 56, 81, 20, 55, 77, 12, 17, 42, 11, 35, 64, 12, 43, 68, 48, 48, 61],
    [26, 104, 142, 38, 91, 98, 34, 90, 103, 20, 90, 129, 7, 49, 68, 31, 47, 45, 35, 57, 48, 24, 54, 57, 1, 15, 40, 34, 36, 48, 29, 58, 68, 1, 14, 38],
];

#[test]
fn wave_replay_distinguishes_menus_play_and_loss() {
    for (i,scene) in WAVE_STAGES.iter().enumerate() {
        let mut rgb = vec![];
        for pos in 0..19200 {
            let k = (pos / 6400 * 4 + pos % 160 / 40)*3;
            rgb.extend(scene[k..k+3].iter().map(|&v|v as u8));
        }
        for code in 37..=42 { assert_eq!(landmark(&rgb,code),code==37+i); }
    }
}

fn landmark(rgb: &[u8], code: usize) -> bool {
    if (37..=42).contains(&code) { return within_scene_distance(rgb,&WAVE_STAGES[code-37],130); }
    if code == 36 {
        // Wait for the animated New Game menu. Tap after the rows settle.
        return rgb.len() == 57600 && within_scene_distance(rgb, &[
            68,102,112,102,154,164,92,141,152,61,94,106,
            85,134,150,127,188,197,112,171,179,73,121,139,
            77,117,131,103,166,185,97,158,176,76,115,129], 60);
    }
    if code == 35 {
        // 125808 frames 109–110 still say Loading, frame 111 says Touch to start.
        return within_scene_distance(rgb, &[175,214,224,169,203,211,169,202,210,171,210,219,
            226,183,150,137,182,160,182,180,156,175,156,135,
            239,187,153,174,186,188,191,187,181,248,192,155], 16);
    }
    if (28..=34).contains(&code) {
        return within_scene_distance(rgb, &ROUTE_SCREENS[code-28],
            [216,216,14,14,60,55,55][code-28]);
    }
    const COUNTRYSIDE: [[i32;36];3] = [[59, 53, 78, 83, 84, 81, 109, 69, 71, 60, 58, 96, 85, 112, 76, 53, 69, 128, 28, 71, 138, 78, 93, 129, 92, 69, 98, 59, 55, 86, 21, 29, 78, 30, 47, 80], [19, 25, 103, 71, 48, 125, 102, 67, 119, 36, 49, 118, 17, 20, 181, 100, 120, 112, 109, 139, 132, 49, 51, 155, 6, 16, 122, 64, 35, 106, 63, 34, 106, 11, 25, 143], [44, 108, 110, 92, 134, 152, 102, 125, 163, 59, 93, 103, 62, 133, 80, 94, 118, 66, 84, 112, 73, 82, 96, 64, 69, 144, 33, 47, 174, 39, 40, 156, 31, 90, 113, 29]];
    if (25..=27).contains(&code) { return matches_scene(rgb, &COUNTRYSIDE[code-25]); }
    if (21..=22).contains(&code) { return matches_scene(rgb, &CAMPAIGN_MENU[code-21]); }
    if code == 24 {
        return rgb.len() == 57600 && rgb.chunks_exact(3).take(160 * 80)
            .filter(|p| p[2] > 180 && p[1] > 140 && p[2].saturating_sub(p[0]) > 35).count() > 5500;
    }
    if code == 23 {
        return rgb.len() == 57600
            && rgb.chunks_exact(3).filter(|p| p.iter().any(|&v| v > 80)).count() > 4500
            && !CAMPAIGN_MENU.iter().any(|scene| matches_scene(rgb, scene));
    }
    // A new scene after loading must be visible and distinct from
    // the known menus. This only permits input, never proves gameplay.
    if code == 20 {
        return rgb.len() == 57600
            && rgb.chunks_exact(3).filter(|p| p.iter().any(|&v| v > 60)).count() > 4500
            && !FLIGHT_MENU.iter().any(|scene| matches_scene(rgb, scene));
    }
    if (14..=19).contains(&code) { return matches_scene(rgb, &FLIGHT_MENU[code-14]); }
    if (10..=13).contains(&code) { return matches_scene(rgb, &SCENES[code-10]); }
    if code == 0 { return lesson_panel(rgb); }
    if code == 7 {
        if rgb.len() != 160 * 120 * 3 { return false; }
        let mut blue = 0;
        let mut paper = 0;
        for (i, p) in rgb.chunks_exact(3).enumerate() {
            let (x, y) = (i % 160, i / 160);
            if (65..95).contains(&x) && (43..80).contains(&y) {
                if p[2] > 160 && p[2].saturating_sub(p[0]) > 100 { blue += 1; }
            } else if p[0] > 165 && p[1] > 145 && p[0] > p[2] {
                paper += 1;
            }
        }
        return (300..650).contains(&blue) && paper > 9500;
    }
    if code == 9 {
        // The running sky occupies most of the first 44 rows. The info
        // panel, course selection, loading and Game Over screens do not.
        if rgb.len() != 160 * 120 * 3 { return false; }
        return rgb[..160*44*3].chunks_exact(3).filter(|p| p[0]<128
            && (118..=230).contains(&p[1]) && p[2]>=200 && p[2]>p[0]+80).count()>5500;
    }
    let pig_tip = [157,157,143,140,142,135,127,139,177,168,153,161,178,169,176,163,171,174,182,207,206,208,208,168,194,195,175,174,181,198,208,174,214,207,156,172,161,189,207,184,209,208,184,182,181,175,183,194];
    let Some(template) = (if code == 8 { Some(&pig_tip) } else { LANDMARKS.get(code-1) }) else { return false };
    let mut sums = [0i32; 48];
    for (i, pixel) in rgb.chunks_exact(3).enumerate() {
        sums[i/3200*8 + (i%160)/20] += pixel.iter().map(|&v| v as i32).sum::<i32>();
    }
    let error: i32 = sums.iter().zip(template).map(|(s,t)| (s/1200-t).abs()).sum();
    error <= 175
}

#[test]
fn phase26b_visual_wait_rejects_wrong_package_and_unrelated_frames() {
    let digest = "FAADA76DE44830390A9B10604AED2CDC9A97BD06EE6045306DAAC50CC6A66C41";
    assert!(bound_landmark(digest, 2.0, 0.0));
    assert!(!bound_landmark(digest, 3.0, 0.0));
    assert!(!bound_landmark(digest, 1.5, 0.0));
    assert!(!bound_landmark(digest, 1.0, 1.0));
    for (i, values) in LANDMARKS.iter().enumerate() {
        let mut rgb = vec![0; 57600];
        for (k,pixel) in rgb.chunks_exact_mut(3).enumerate() {
            pixel.fill(values[k/3200*8 + (k%160)/20] as u8);
        }
        for code in 1..=6 {
            assert_eq!(landmark(&rgb, code), i+1 == code);
            assert!(!landmark(&vec![0; 57600], code));
        }
    }
}

fn lesson_panel(rgb: &[u8]) -> bool {
    let samples: [i32; 30] = [46,62,70,170,74,65,48,66,72,71,65,73,51,68,71,63,67,54,27,49,63,53,42,31,66,153,160,156,150,135];
    let mut error = 0;
    for (i,expected) in samples.iter().enumerate() {
        let at = ((25+14*(i/6))*160+30+18*(i%6))*3;
        let gray = rgb[at..at+3].iter().map(|v| i32::from(*v)).sum::<i32>() / 3;
        error += (gray-expected).abs();
    }
    error <= 120
}
#[test]
fn phase12_visual_wait_requires_released_contacts() {
    assert!(plan("3000;100,G,0,0;200,D,1,1;300,U,1,1").is_ok());
    assert!(plan("3000;100,D,1,1;150,G,0,0;200,U,1,1").is_err());
    assert!(!lesson_panel(&vec![0;160*120*3]));
    assert!(!lesson_panel(&vec![77;160*120*3]));
}
#[test]
fn phase1_reject_invalid_replay() {
    assert!(plan("108000;99000,D,130,200;99100,U,130,200").is_ok());
    assert!(plan("108001").is_err());
    assert!(plan("9000;100,D,0,1;200,M,1,1;300,U,2,3").is_ok());
    for bad in [
        "9000;1,M,1,2",
        "9000;100,D,1,1",
        "9000;100,D,0,0;10,U,1,1",
        "9000;100,D,NaN,0;300,U,0,1",
    ] {
        assert!(plan(bad).is_err());
    }
}

#[test]
fn phase5_nested_polls_emit_only_one_script_quit() {
    // Exit callbacks can reenter the run loop. Keep real host events flowing.
    for (i, command) in ["1000", "1000;100,D,1,2;200,U,1,2", "1000;100,D,1,2;200,U,1,2", "1000", "1000;100,D,1,2;200,U,1,2", "1000"].iter().enumerate() {
        LAUNCH_PROBE.with(|p|p.set(if i==0 { "" } else { "homeReturn" }));
        let path = std::env::temp_dir().join(format!("idared-p5-{}-{i}.log", std::process::id()));
        let log = File::create_new(&path).unwrap();
        let frames = log.try_clone().unwrap();
        let (end, queue) = plan(command).unwrap();
        let age = [1100, 500, 120, 1100, 1100, 5][i];
        STATE.with(|s| *s.borrow_mut() = Some(Pilot {
            scripted: true,
            tablet: false,
            tutorial_route: false,
            world_choice: false,
            device_notice: false,
            opening: false,
            edge: None,
            tilt: None,
            motion_logged: 0,
            review_index: 0,
            briefing: None,
            quit_sent: false,
            adaptive: false,
            start: Instant::now(),
            end, queue, log, frames, next: 0, layer_samples: 0, count: 0,
            presents: PresentTimes::default(),
        }));
        if i == 5 {
            STATE.with(|s| s.borrow_mut().as_mut().unwrap().scripted = false);
            assert!(!blocked_by_prompt());
            STATE.with(|s| s.borrow_mut().as_mut().unwrap().scripted = true);
            assert!(blocked_by_prompt());
        }
        let first = poll_at(None, (1, 1), Some(age));
        let second = poll_at(None, (320, 480), Some(age));
        let real = poll(Some(Event::Quit), (320, 480));
        STATE.with(|s| *s.borrow_mut() = None);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        LAUNCH_PROBE.with(|p|p.set(""));
        if i == 3 {
            assert!(matches!(first, Some(Event::HomeButton)));
            assert!(text.contains("HOME 1100"));
        } else {
            assert!(matches!(first, Some(Event::Quit)));
        }
        assert!(second.is_none(), "nested synthetic quit or input: {text}");
        assert!(matches!(real, Some(Event::Quit)));
        assert_eq!(text.lines().count(), if i==3 || i==5 { 2 } else { 1 });
        assert!(text.starts_with(["END", "LATE", "SIZE", "END", "END", "BLOCKED"][i]));
    }
}

pub fn geometry_budget(slot: usize) -> bool {
    thread_local! { static N: std::cell::Cell<[usize;3]> = const {std::cell::Cell::new([0;3])}; }
    N.with(|cell| {
        let mut counts = cell.get();
        if counts[slot] >= 24 {return false}
        counts[slot] += 1;
        cell.set(counts);
        true
    })
}

thread_local! {static LAUNCH_PROBE: std::cell::Cell<&'static str>=const{std::cell::Cell::new("")};}
pub fn probe(key:&str)->bool {LAUNCH_PROBE.with(|p|p.get()==key)}
pub fn automated() -> bool {
    STATE.with(|s| s.try_borrow().map(|p|p.is_some()).unwrap_or(true))
}

thread_local! {
    static COUNTER: std::cell::Cell<(i32,u32)> = const { std::cell::Cell::new((0,0)) };
}
// Counterfactual probe in the isolated Windows replay only.
pub fn nil_probe() -> i32 {
    COUNTER.with(|c| {
        let (sign,n) = c.get();
        if sign == 0 { return 0; }
        if n < 4 { eprintln!("p25 compare-nil sign={sign} index={n}"); }
        c.set((sign,n.saturating_add(1)));
        sign
    })
}

fn is_world_prompt(title: &str, message: &str, buttons: &[String]) -> bool {
    title == "Pick world type" && message == "\n" && buttons == ["Flat", "Normal"]
}

#[test]
fn phase26c_visual_world_prompt_is_exact() {
    let keys = ["Flat".to_string(), "Normal".to_string()];
    assert!(is_world_prompt("Pick world type", "\n", &keys));
    assert!(!is_world_prompt("Pick world type", "Buy", &keys));
    assert!(!is_world_prompt("Pick world type", "\n", &["Allow".to_owned()]));
    assert!(!is_world_prompt("Allow?", "\n", &keys));
}

#[test]
fn phase26_cue_requires_blue_center_paper_and_correct_package() {
    let digest = "FAADA76DE44830390A9B10604AED2CDC9A97BD06EE6045306DAAC50CC6A66C41";
    assert!(bound_landmark(digest, 7.0, 0.0));
    assert!(!bound_landmark("other", 7.0, 0.0));
    let mut rgb = [222u8, 201, 161].repeat(160 * 120);
    assert!(!landmark(&rgb, 7));
    for y in 50..70 {
        for x in 70..90 {
            let pos = 3 * (y*160+x);
            rgb[pos..pos+3].copy_from_slice(&[24,132,240]);
        }
    }
    assert!(landmark(&rgb, 7));
    assert!(!landmark(&[0u8,0,255].repeat(160*120), 7));
}

// Windows measurement only. Fixed counters, no dereferences, allocations or
// per-call output, and no additional GL operations.
#[derive(Default)]
struct GapCounts {
    last: u64,
    printed: u32,
    calls: u64,
    copies: u64,
    small: u64,
    bytes: u64,
    last_lr: u32,
    last_len: u32,
    alloc: u64,
    io: u64,
}
thread_local! { static GAP: std::cell::Cell<GapCounts> = Default::default(); }
pub fn count_guest_api(name: &str, len: u32, lr: u32) {
    GAP.with(|slot| {
        let mut g = slot.take();
        g.calls += 1;
        match name {
            "_memcpy" | "_memmove" => {
                g.copies += 1;
                if len <= 8 { g.small += 1; }
                g.bytes += u64::from(len);
                g.last_lr = lr;
                g.last_len = len;
            }
            "_malloc" | "_free" | "_calloc" | "_realloc" => g.alloc += 1,
            "_open" | "_read" | "_fread" | "_fopen" => g.io += 1,
            _ => (),
        }
        slot.set(g);
    });
}
fn report_gap(log: &mut File, now: u64) {
    GAP.with(|slot| {
        let g = slot.take();
        let mut printed = g.printed;
        if now.saturating_sub(g.last) >= 500 && printed < 24 {
            writeln!(log, "GAP {} {now} calls={} copies={} small={} bytes={} last_lr={:#x} last_len={} alloc={} io={}",
                g.last, g.calls, g.copies, g.small, g.bytes, g.last_lr, g.last_len, g.alloc, g.io).unwrap();
            printed += 1;
        }
        slot.set(GapCounts { last: now, printed, ..Default::default() });
    });
}

fn interrupt(p:&mut Pilot, now:u64){
    if !crate::marks::takeover(){return}
    p.scripted = false;
    // Finish only releases belonging to contacts already held at takeover.
    let mut release=VecDeque::new();
    for &(t,op,x,y) in &p.queue {
        if op=='D'{break}
        if op=='B'{continue}
        if matches!(op,'F'|'U') {release.push_back((t,op,x,y))}
    }
    writeln!(p.log,"MANUAL {now} {} pending",p.queue.len()).unwrap();
    p.queue=release;
    p.tilt=None;
}
pub fn manual_keys(){
    STATE.with(|s|if let Some(p)=s.borrow_mut().as_mut(){
        let now=p.start.elapsed().as_millis()as u64;
        interrupt(p,now);
    })
}
pub fn replay_tilt() -> Option<(f32, f32)> {
    STATE.with(|cell| cell.try_borrow().ok()?.as_ref()?.tilt)
}

pub fn motion_callback(x: f64, y: f64, z: f64) {
    STATE.with(|cell| {
        let Ok(mut state) = cell.try_borrow_mut() else { return };
        if let Some(p) = state.as_mut() {
            let t = p.start.elapsed().as_millis() as u64;
            if t >= p.motion_logged {
                p.motion_logged = t + 1000;
                writeln!(p.log, "ACCEL {t} {x:.4} {y:.4} {z:.4}").unwrap();
            }
        }
    });
}

#[test]
fn phase28_tilt_controls_bounded_and_independent_of_touches() {
    assert!(plan("5000;100,D,10,20;200,L,0,200;300,L,100,100;400,U,10,20").is_ok());
    for invalid in ["5000;100,L,201,100","5000;100,L,50,240","5000;100,L,NaN,120"] {
        assert!(plan(invalid).is_err());
    }
}

#[test]
fn phase28_running_cue_excludes_partial_sky_and_other_games() {
    let game = "AD41A2C6AF3EB3001A0BC0DDECEEEF37CE2799343B654F2C89321F65E5A7816A";
    assert!(bound_landmark(game,9.,0.));
    assert!(!bound_landmark(LEVEL_PACKAGE,9.,0.));
    let mut rgb = vec![0;160*120*3];
    rgb[..5000*3].copy_from_slice(&[60,160,222].repeat(5000));
    assert!(!landmark(&rgb,9));
    rgb[..6400*3].copy_from_slice(&[60,160,222].repeat(6400));
    assert!(landmark(&rgb,9));
}

#[test]
fn phase28_no_external_url_handoff_in_automated_runs() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let log = File::open("Cargo.toml").unwrap();
    let frames = log.try_clone().unwrap();
    let (end, queue) = plan("1000").unwrap();
        STATE.with(|s| *s.borrow_mut() = Some(Pilot {
            scripted: true,
            tablet: false,
            tutorial_route: false,
            world_choice: false,
            device_notice: false,
            opening: false,
            edge: None,
            tilt: None,
            motion_logged: 0,
            review_index: 0,
            briefing: None,
            quit_sent: false,
            adaptive: false,
            start: Instant::now(),
            end, queue, log, frames, next: 0, layer_samples: 0, count: 0,
            presents: PresentTimes::default(),
        }));

    assert!(automated());
    let answer = crate::window::open_url(env, "");
    STATE.with(|s| *s.borrow_mut() = None);
    assert_eq!(answer.unwrap_err(), "blocked by the isolated Windows pilot");
}


// Wall time for selected disjoint operations on the presenting thread.
// Keep per-call output out of the rendering and audio loops.
thread_local! {
    static COSTS: std::cell::Cell<[(u64, u64); 5]> = const { std::cell::Cell::new([(0,0); 5]) };
}
pub(crate) struct TimeScope(usize, Instant);
pub(crate) fn timed(slot: usize) -> TimeScope { TimeScope(slot, Instant::now()) }
impl Drop for TimeScope {
    fn drop(&mut self) {
        let ns = self.1.elapsed().as_nanos() as u64;
        COSTS.with(|cell| {
            let mut samples = cell.get();
            samples[self.0].0 += 1;
            samples[self.0].1 += ns;
            cell.set(samples);
        });
    }
}


// Sample host calls at a prime interval to distinguish expensive guest loops
// from periods spent servicing framework requests. No guest arguments logged.
thread_local! {
    static COUNTDOWN: std::cell::Cell<u32> = const { std::cell::Cell::new(97) };
    static CALL_COST: RefCell<HashMap<(&'static str, u32), (u64, u64)>> = RefCell::new(HashMap::new());
    static CALLS: RefCell<HashMap<(&'static str, u32), u32>> = RefCell::new(HashMap::new());
}
// At natural scheduler boundaries only. Group PCs into 256-byte blocks so
// tight guest loops are distinguishable from frequent host function calls.
thread_local! {
    static QUANTA: RefCell<HashMap<u32,u32>> = RefCell::new(HashMap::new());
}
pub fn record_quantum(pc: u32) {
    QUANTA.with(|q| {
        let mut q = q.borrow_mut();
        if q.len() < 4096 {
            let hits = q.entry(pc & !255).or_default();
            *hits = hits.saturating_add(1);
        }
    });
}
// Inclusive host wall time, including nested guest work. Never add nested
// measurements to estimate total CPU utilization.
pub fn record_call_cost(symbol: &'static str, lr: u32, elapsed: std::time::Duration) {
    CALL_COST.with(|table| {
        let mut costs = table.borrow_mut();
        if costs.len() >= 512 && !costs.contains_key(&(symbol, lr)) { return; }
        let value = costs.entry((symbol, lr)).or_default();
        value.0 += 1;
        value.1 += elapsed.as_nanos() as u64;
    });
}
pub fn sample_call() -> bool {
    COUNTDOWN.with(|n| {
        let left = n.get() - 1;
        n.set(if left == 0 { 97 } else { left });
        left == 0
    })
}
pub fn record_call(symbol: &'static str, lr: u32) {
    load_trace::host(symbol, lr);
    CALLS.with(|calls| *calls.borrow_mut().entry((symbol,lr)).or_default() += 1);
}


thread_local! { static BODY_TRIAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
thread_local! {
    static CORDY_LOCAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BOUNCE_AUDIO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static RENDER_STATS: std::cell::Cell<[u32;6]> = const { std::cell::Cell::new([0;6]) };
}

// Diagnostic only. Arm on one completed presentation, measure the next frame.
// Count nonblack pixels without retaining additional screenshots.
#[derive(Default)]
struct CordyProbe {
    next: usize,
    armed: bool,
    draws: usize,
}
impl CordyProbe {
    fn presented(&mut self, ms: u128) {
        self.armed = false;
        self.draws = 0;
        let targets = [17000, 22000, 30000, 41000];
        while self.next < targets.len() && ms >= targets[self.next] {
            self.next += 1;
            self.armed = true;
        }
    }
    fn take_draw(&mut self) -> bool {
        if !self.armed || self.draws >= 8 { return false; }
        self.draws += 1;
        true
    }
}
thread_local! {
    static CORDY_PROBE: RefCell<CordyProbe> = RefCell::new(CordyProbe::default());
}
fn cordy_pixels(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4).filter(|p| p[..3] != [0,0,0]).count()
}

fn cordy_sampling() -> bool {
    cordy_local() && CORDY_PROBE.with(|c| {
        let p = c.borrow();
        p.armed && p.draws < 8
    })
}

pub fn cordy_ram(bytes: &[u8]) {
    if cordy_local() && CORDY_PROBE.with(|c| c.borrow().armed) {
        log!("CORDY_RAM lit={}",cordy_pixels(bytes));
    }
}

fn cordy_clip(v: [f32;3], mv: &[f32;16], pr: &[f32;16]) -> [f32;4] {
    let transform = |m: &[f32;16], a: [f32;4]| -> [f32;4] {
        std::array::from_fn(|r| (0..4).map(|i| m[i*4+r]*a[i]).sum())
    };
    transform(pr, transform(mv,[v[0],v[1],v[2],1.0]))
}

pub unsafe fn cordy_vertices(g: &mut dyn GLES, mem: &crate::mem::Mem, addr: u32, kind: u32, n: i32) -> Option<[f32;16]> {
    if !cordy_local() || !(1..=2048).contains(&n) || kind != gl::UNSIGNED_SHORT { return None; }
    let mut element = 0;
    g.GetIntegerv(gl::ELEMENT_ARRAY_BUFFER_BINDING, &mut element);
    let mut mode = 0;
    let mut fb = 0;
    g.GetIntegerv(gl::MATRIX_MODE, &mut mode);
    g.GetIntegerv(gl::FRAMEBUFFER_BINDING_OES, &mut fb);
    if mode != gl::MODELVIEW as i32 || fb != 1 { return None; }
    if art28() {
        let mut tex=0;
        g.GetIntegerv(gl::TEXTURE_BINDING_2D,&mut tex);
        if unity_art::screen_texture(tex) && n%3==0 {
            let mut mv=[0.;16];
            let mut pr=[0.;16];
            g.GetFloatv(gl::MODELVIEW_MATRIX,mv.as_mut_ptr());
            g.GetFloatv(gl::PROJECTION_MATRIX,pr.as_mut_ptr());
            let adjusted=cordy_screen_projection(pr)?;
            CORDY_CAMERA.with(|c|c.set(Some((mv,pr))));
            g.LoadMatrixf(adjusted.as_ptr());
            return Some(mv);
        }
        if unity_art::is_font(tex) {
            let mut mv=[0.;16];
            let mut pr=[0.;16];
            g.GetFloatv(gl::MODELVIEW_MATRIX,mv.as_mut_ptr());
            g.GetFloatv(gl::PROJECTION_MATRIX,pr.as_mut_ptr());
            // The verified font is an overlay. Unity can use indexed GPU buffers here.
            let adjusted=if pr[11]==-1. {
                let (camera,projection)=CORDY_CAMERA.with(|c|c.get())?;
                if projection!=pr {return None;}
                let result=cordy_label(camera,mv,pr)?;
                if n<=120 && CORDY_TEXT_LOG.with(|x|{let k=x.get();x.set(k.saturating_add(1));k<5}) {
                    log!("CORDY_LABEL n={n} camera={camera:?} mv={mv:?} adjusted={result:?}");
                }
                result
            } else {cordy_canvas(cordy_overlay_matrix(mv,pr)?)};
            g.LoadMatrixf(adjusted.as_ptr());
            return Some(mv);
        }
    }
    let size = n as u32 * 2;
    if element != 0 || addr < mem.null_segment_size() || addr.checked_add(size).is_none() { return None; }
    let bytes = mem.bytes_at(crate::mem::ConstPtr::<u8>::from_bits(addr),size);
    let ids: Vec<_> = bytes.chunks_exact(2).map(|v| u16::from_le_bytes([v[0],v[1]])).collect();
    let vertices = g.pilot_positions(&ids)?;
    let mut mv = [0f32;16];
    let mut pr = [0f32;16];
    g.GetFloatv(gl::MODELVIEW_MATRIX,mv.as_mut_ptr());
    g.GetFloatv(gl::PROJECTION_MATRIX,pr.as_mut_ptr());
    let adjusted = cordy_depth_matrix(mv,pr,&vertices)?;
    let adjusted = if art28() { cordy_canvas(adjusted) } else { adjusted };
    if !cordy_sampling() {
        g.LoadMatrixf(adjusted.as_ptr());
        return Some(mv);
    }
    let mut bounds = [[f32::INFINITY,f32::NEG_INFINITY];4];
    let mut inside = 0;
    for v in vertices {
        let [x,y,z,w] = cordy_clip(v,&mv,&pr);
        if !w.is_finite() || w <= 0.0 || ![x,y,z].iter().all(|a| a.is_finite()) {return None;}
        for (b,f) in bounds.iter_mut().zip([v[2],x/w,y/w,z/w]) {
            b[0]=b[0].min(f);
            b[1]=b[1].max(f);
        }
        if x.abs()<=w && y.abs()<=w && z.abs()<=w {inside+=1;}
    }
    g.LoadMatrixf(adjusted.as_ptr());
    log!("CORDY_DEPTH corrected_z={} n={n}",cordy_clip([0.;3],&adjusted,&pr)[2]);
    log!("CORDY_CLIP n={n} inside={inside} raw_z_ndc_xyz={bounds:?}");
    Some(mv)
}


thread_local! {
    static CORDY_CAMERA:std::cell::Cell<Option<([f32;16],[f32;16])>>=const {std::cell::Cell::new(None)};
    static CORDY_TEXT_LOG:std::cell::Cell<u8>=const {std::cell::Cell::new(0)};
}

// Text uses object-to-world, while the adjacent overlay mesh supplies
// the rigid view transform. Invert its rotation by transposition.
fn cordy_label(view:[f32;16],mv:[f32;16],pr:[f32;16])->Option<[f32;16]> {
    let canvas=cordy_screen_projection(pr)?;
    if !mv.iter().chain(view.iter()).all(|x|x.is_finite()) {return None;}
    for a in 0..3 {
        for b in 0..3 {
            let dot:f32=(0..3).map(|i|view[4*a+i]*view[4*b+i]).sum();
            if (dot-if a==b {1.}else{0.}).abs()>0.001 {return None;}
        }
    }
    let mut out=canvas;
    for j in 0..4 {
        for axis in 0..2 {
            let v:f32=(0..3).map(|i|view[4*axis+i]*(mv[4*j+i]-if j==3 {view[12+i]}else{0.})).sum();
            out[4*j+axis]=canvas[axis*5]*v+if j==3 {canvas[12+axis]}else{0.};
        }
    }
    Some(out)
}

#[test]
fn phase28_cordy_label_camera() {
    let p=[1.1547005,0.,0.,0.,0.,1.7320508,0.,0.,0.,0.,-1.004008,-1.,0.,0.,-2.004008,0.];
    let mut camera=[-1.,0.,0.,0.,0.,1.,0.,0.,0.,0.,1.,0.,5.,-3.5,-4.,1.];
    let mut mv=camera;
    mv[12]-=640.;
    mv[13]-=376.;
    let m=cordy_label(camera,mv,p).unwrap();
    assert!(m[12].abs()<0.001 && m[13].abs()<0.001);
    camera[0]=0.;
    assert!(cordy_label(camera,mv,p).is_none());
}

// Screen Space writes clip coordinates independently of the scene camera.
// Choose the eye-space plane that maps to z=0 and account for the w divide.
fn cordy_screen_projection(p:[f32;16])->Option<[f32;16]> {
    if !p.iter().all(|n|n.is_finite()) || [1,2,3,4,6,7,8,9].iter().any(|&i|p[i]!=0.)
        || [0,5,10].iter().any(|&i|p[i].abs()<0.000001) {return None;}
    let z=-p[14]/p[10];
    let w=z*p[11]+p[15];
    if !w.is_finite() || w<=0. {return None;}
    Some([2.*w/1280./p[0],0.,0.,0.,0.,2.*w/752./p[5],0.,0.,0.,0.,0.,0.,
        (-w-p[12])/p[0],(w-p[13])/p[5],z,1.])
}

#[test]
fn phase28_cordy_title_and_map_canvas() {
    let mut p=[1.1547005,0.,0.,0.,0.,1.7320508,0.,0.,0.,0.,-1.004008,-1.,0.,0.,-2.004008,0.];
    let m=cordy_screen_projection(p).unwrap();
    for (x,y) in [(0.,0.),(1280.,752.),(1088.,639.2)] {
        let [a,b,z,w]=cordy_clip([x,-y,0.],&m,&p);
        assert!((a/w-(x/640.-1.)).abs()<0.00001 && (b/w-(1.-y/376.)).abs()<0.00001 && z.abs()<0.00001);
    }
    p[10]=0.;
    assert!(cordy_screen_projection(p).is_none());
}

// Undo the world camera translation, preserving per-label object offsets.
// SilverTree Screen Space canvas dimensions from the level and shader.
fn cordy_canvas(mut mv:[f32;16])->[f32;16] {
    let sx=1200./1280.;
    let sy=800./752.;
    mv[0]=sx;
    mv[5]=sy;
    mv[12]=(mv[12]+640.)*sx-600.;
    mv[13]=(mv[13]-475.)*sy+400.;
    mv
}

#[test]
fn phase28_cordy_canvas_preserves_labels() {
    let mut mv=[0.;16];
    mv[12]=-640.;
    mv[13]=475.;
    let base=cordy_canvas(mv);
    assert_eq!([base[12],base[13]],[-600.,400.]);
    mv[12]+=640.;
    mv[13]-=376.;
    let label=cordy_canvas(mv);
    assert!(label[12].abs()<0.001 && label[13].abs()<0.001);
}

// Match the saved Cordy orthographic camera and only its flat, clipped layer.
// Preserve the XY transform, depth test, texture, and projection stack.
fn cordy_depth_matrix(mv: [f32;16], pr: [f32;16], vertices: &[[f32;3]]) -> Option<[f32;16]> {
    if vertices.is_empty() || !vertices.iter().all(|v| v[2] == 0. && v.iter().all(|f| f.is_finite())) {return None;}
    cordy_overlay_matrix(mv,pr)
}
fn cordy_overlay_matrix(mut mv:[f32;16],pr:[f32;16])->Option<[f32;16]> {
    let camera = [1.,0.,0.,0., 0.,1.,0.,0., 0.,0.,-1.,0., mv[12],mv[13],-181.04395,1.];
    let projection = [1./600.,0.,0.,0., 0.,1./400.,0.,0., 0.,0.,-0.13157895,0., 0.,0.,-1.0394737,1.];
    if !mv.iter().zip(camera).all(|(x,y)| (*x-y).abs() < 0.0001)
        || !pr.iter().zip(projection).all(|(x,y)| (*x-y).abs() < 0.000001) {
        return None;
    }
    mv[14] = -pr[14] / pr[10];
    Some(mv)
}

#[test]
fn phase28_cordy_depth_only_moves_clipped_flat_layer() {
    let mv = [1.,0.,0.,0., 0.,1.,0.,0., 0.,0.,-1.,0., -640.,475.,-181.04395,1.];
    let mut pr = [1./600.,0.,0.,0., 0.,1./400.,0.,0., 0.,0.,-0.13157895,0., 0.,0.,-1.0394737,1.];
    let v = [480.,-270.,0.];
    let changed = cordy_depth_matrix(mv,pr,&[v]).unwrap();
    let before = cordy_clip(v,&mv,&pr);
    let after = cordy_clip(v,&changed,&pr);
    assert!(before[2]>1. && after[2].abs()<0.000001);
    for i in [0,1,3] { assert_eq!(before[i],after[i]); }
    assert!(cordy_depth_matrix(mv,pr,&[v,[0.,0.,-175.]]).is_none());
    assert!(cordy_depth_matrix(mv,pr,&[]).is_none());
    assert!(cordy_depth_matrix(changed,pr,&[v]).is_none());
    assert!(cordy_depth_matrix(mv,pr,&[[f32::NAN,0.,0.]]).is_none());
    pr[11] = -1.;
    assert!(cordy_depth_matrix(mv,pr,&[v]).is_none());
}

#[test]
fn phase28_cordy_clip_observed_orthographic_depth() {
    let mv = [1.,0.,0.,0., 0.,1.,0.,0., 0.,0.,-1.,0., -640.,475.,-181.04395,1.];
    let pr = [1./600.,0.,0.,0., 0.,1./400.,0.,0., 0.,0.,-0.13157895,0., 0.,0.,-1.0394737,1.];
    let [x,y,z,w] = cordy_clip([640.,-475.,0.],&mv,&pr);
    assert_eq!([x,y,w],[0.,0.,1.]);
    assert!((z-22.7821).abs()<0.001);
    assert!(cordy_clip([640.,-475.,-175.],&mv,&pr)[2].abs()<1.);
}

// Sample the sequence of guest clears and draw calls for a single frame
// per two-second interval. Read a few pixels only on full screen surfaces.
thread_local! {
    static AUDIT: std::cell::Cell<(u128,usize)> = const { std::cell::Cell::new((0,0)) };
}
pub unsafe fn audit_quad(g: &mut dyn GLES, mem: &crate::mem::Mem, first: i32, count: i32, mode: u32) {
    if count != 4 || !probe("frameAudit") || !(0..=4096).contains(&first) { return; }
    let (bucket,left) = AUDIT.with(|a| a.get());
    if left == 0 || g.IsEnabled(gl::DEPTH_TEST) == 0 { return; }
    let mut args = [0i32; 4];
    for (key, out) in [gl::VERTEX_ARRAY_BUFFER_BINDING,gl::VERTEX_ARRAY_TYPE,
        gl::VERTEX_ARRAY_SIZE,gl::VERTEX_ARRAY_STRIDE].into_iter().zip(args.iter_mut()) {
        g.GetIntegerv(key,out);
    }
    echo!("auditQuad t={} i={} mode={mode} args={args:?}",bucket*2,64-left);
    let [0,kind,size,stride] = args else { return };
    if kind != gl::FLOAT as i32 || !(2..=4).contains(&size) || !(0..=256).contains(&stride) {return;}
    let mut ptr = std::ptr::null();
    g.GetPointerv(gl::VERTEX_ARRAY_POINTER,&mut ptr);
    let base = mem.unchecked_ptr_at(crate::mem::ConstPtr::<u8>::from_bits(0),0) as usize;
    let Some(offset) = (ptr as usize).checked_sub(base) else {return};
    let step = if stride == 0 {size*4} else {stride};
    let mut vertices = [[0f32;4];4];
    for (i,vertex) in vertices.iter_mut().enumerate() {
        let Some(a) = offset.checked_add((first as usize+i)*step as usize) else {return};
        let Ok(addr) = u32::try_from(a) else {return};
        let Some(bytes) = mem.get_bytes_fallible(crate::mem::ConstVoidPtr::from_bits(addr),size as u32*4) else {return};
        vertex[3] = 1.;
        for (v,chunk) in vertex.iter_mut().zip(bytes.chunks_exact(4)) {
            *v = f32::from_le_bytes(chunk.try_into().unwrap());
        }
    }
    echo!("auditXYZ t={} i={} {vertices:?}",bucket*2,64-left);
}
pub unsafe fn frame_audit(g: &mut dyn GLES, stage: &str, count: i32) {
    if !probe("frameAudit") { return; }
    AUDIT.with(|a| {
        if stage == "output" {
            let ms = STATE.with(|s| s.borrow().as_ref().map_or(0,|p|p.start.elapsed().as_millis()));
            let bucket = ms / 2000;
            a.set((bucket, if bucket != a.get().0 { 64 } else { 0 }));
            return;
        }
        let (bucket,left) = a.get();
        if left == 0 { return; }
        a.set((bucket,left-1));
        let mut vp = [0i32;4];
        g.GetIntegerv(gl::VIEWPORT,vp.as_mut_ptr());
        if !matches!(vp,[0,0,320,480]|[0,0,480,320]) ||
            g.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES) != gl::FRAMEBUFFER_COMPLETE_OES { return; }
        let mut tex = 0i32;
        g.GetIntegerv(gl::TEXTURE_BINDING_2D,&mut tex);
        let mut pixels = [0u32; 6];
        for (i,(x,y)) in [(vp[2]/12,vp[3]/2),(vp[2]*11/12,vp[3]/2),(vp[2]/2,vp[3]/2)].into_iter().enumerate() {
            g.ReadPixels(x,y,2,1,gl::RGBA,gl::UNSIGNED_BYTE,pixels.as_mut_ptr().add(i*2).cast());
        }
        if count > 0 && left >= 12 {
            let mut projection = [0f32; 16];
            let mut model = [0f32; 16];
            let mut clear = [0f32; 4];
            g.GetFloatv(gl::PROJECTION_MATRIX, projection.as_mut_ptr());
            g.GetFloatv(gl::MODELVIEW_MATRIX, model.as_mut_ptr());
            g.GetFloatv(gl::COLOR_CLEAR_VALUE, clear.as_mut_ptr());
            let mut modes = [0i32; 6];
            for (p, value) in [gl::DEPTH_FUNC, gl::CULL_FACE_MODE, gl::FRONT_FACE,
                                gl::BLEND_SRC, gl::BLEND_DST, gl::VERTEX_ARRAY_TYPE]
                .into_iter().zip(modes.iter_mut()) {
                g.GetIntegerv(p, value);
            }
            let flags = [gl::DEPTH_TEST, gl::CULL_FACE, gl::BLEND, gl::FOG,
                         gl::ALPHA_TEST, gl::TEXTURE_2D].map(|cap| g.IsEnabled(cap));
            echo!("auditState t={} i={} clear={clear:?} flags={flags:?} modes={modes:x?} p={projection:?} m={model:?}",bucket*2,64-left);
        }
        echo!("frameAudit t={} i={} {} {} tex={} vp={} pixels={:08x},{:08x},{:08x}",bucket*2,64-left,stage,count,tex,vp[2],pixels[0],pixels[2],pixels[4]);
    });
}
pub unsafe fn cordy_probe(g: &mut dyn GLES, stage: &str, count: i32, rect: (u32,u32,u32,u32)) {
    if matches!(stage,"output"|"clear") { frame_audit(g,stage,count); }
    if !cordy_local() { return; }
    CORDY_PROBE.with(|cell| {
        let mut probe = cell.borrow_mut();
        let output = stage == "output";
        let draw = !output && stage != "source";
        if !output && (!probe.armed || (draw && !probe.take_draw())) { return; }
        STATE.with(|s| {
            let mut state = s.borrow_mut();
            let Some(p) = state.as_mut() else { return };
            let ms = p.start.elapsed().as_millis();
            let (x,y,w,h) = rect;
            if probe.armed && (w,h) == (480,320) {
                let mut viewport = [0i32;4];
                let mut fb = 0;
                let mut tex = 0;
                g.GetIntegerv(gl::VIEWPORT, viewport.as_mut_ptr());
                g.GetIntegerv(gl::FRAMEBUFFER_BINDING_OES, &mut fb);
                g.GetIntegerv(gl::TEXTURE_BINDING_2D, &mut tex);
                if !draw || (fb == 1 && viewport == [0,0,480,320]
                    && g.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES) == gl::FRAMEBUFFER_COMPLETE_OES) {
                    let mut pixels = vec![0u8;480*320*4];
                    g.ReadPixels(x as _, y as _,480,320, gl::RGBA,gl::UNSIGNED_BYTE,pixels.as_mut_ptr().cast());
                    let lit = cordy_pixels(&pixels);
                    let _ = writeln!(p.log,"CORDY_RGB {ms} sample={} {stage} n={} count={count} fb={fb} tex={tex} lit={lit}",probe.next,probe.draws);
                    if draw {
                        let mut mv = [0f32;16];
                        let mut pr = [0f32;16];
                        g.GetFloatv(gl::MODELVIEW_MATRIX,mv.as_mut_ptr());
                        g.GetFloatv(gl::PROJECTION_MATRIX,pr.as_mut_ptr());
                        let _ = writeln!(p.log,"CORDY_MATRIX {ms} mv={mv:?} pr={pr:?}");
                    }
                } else {
                    let _ = writeln!(p.log,"CORDY_SKIP {ms} {stage} fb={fb} viewport={viewport:?}");
                }
            }
            if output { probe.presented(ms); }
        });
    });
}
#[test]
fn phase28_cordy_probe_bounded_and_ignores_alpha() {
    let mut p = CordyProbe::default();
    p.presented(16999);
    assert!(!p.take_draw());
    p.presented(23000);
    assert_eq!(p.next,2);
    for _ in 0..8 { assert!(p.take_draw()); }
    assert!(!p.take_draw());
    p.presented(23001);
    assert!(!p.take_draw());
    p.presented(44000);
    assert!(p.take_draw());
    p.presented(45000);
    assert!(!p.take_draw());
    assert_eq!(cordy_pixels(&[0,0,0,255, 0,1,0,0, 0,0,0,0]),1);
}

pub fn cordy_local() -> bool { CORDY_LOCAL.with(|x| x.get()) }
pub fn bounce_audio() -> bool { BOUNCE_AUDIO.with(|x| x.get()) }
pub fn render_stat(slot: usize, amount: u32) {
    RENDER_STATS.with(|cell| {
        let mut values = cell.get();
        if slot >= 3 { values[slot] = values[slot].max(amount); }
        else { values[slot] = values[slot].saturating_add(amount); }
        cell.set(values);
    });
}
pub fn body_trial() -> bool { BODY_TRIAL.with(|v| v.get()) }

// Reading the clock twice per guest return distorts high-frequency dispatch.
// Keep counts and timings as raw samples, never extrapolate short windows.
thread_local! {
    static CPU_INTERVAL: std::cell::Cell<u32> = const { std::cell::Cell::new(101) };
}
#[inline]
pub(crate) fn sample_cpu_time() -> Option<TimeScope> {
    CPU_INTERVAL.with(|c| {
        let n = c.get();
        if n > 1 { c.set(n - 1); None }
        else { c.set(101); Some(timed(0)) }
    })
}

#[cfg(test)]
#[test]
fn phase28_sample_cpu_time_exact_intervals() {
    CPU_INTERVAL.with(|c| c.set(101));
    for i in 1..=303 { assert_eq!(sample_cpu_time().is_some(), i % 101 == 0); }
}

// Observe long loads independently of the next presented frame. No guest
// pointers are dereferenced on the observer thread. Samples are approximate.
pub(crate) mod load_trace {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};
    pub(super) static ARMED: AtomicBool = AtomicBool::new(false);
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static SEQ: AtomicU64 = AtomicU64::new(0);
    static RECENT: std::sync::Mutex<std::collections::VecDeque<(u64, usize, [u8;48], u32)>> =
        std::sync::Mutex::new(std::collections::VecDeque::new());
    pub(super) fn begin_touch() {
        if ARMED.swap(false, Relaxed) { ACTIVE.store(true, Relaxed); }
    }
    pub(crate) fn active() -> bool { ACTIVE.load(Relaxed) }
    pub(crate) fn note(tid: usize, label: &str, addr: u32) {
        if !active() { return; }
        if SEQ.load(Relaxed) >= 250000 { return; }
        let mut bytes = [0;48];
        let len = label.len().min(bytes.len());
        bytes[..len].copy_from_slice(&label.as_bytes()[..len]);
        if let Ok(mut q) = RECENT.try_lock() {
            if q.len() == 32 { q.pop_front(); }
            q.push_back((SEQ.fetch_add(1, Relaxed)+1,tid,bytes,addr));
        }
    }
    fn dump() {
        let Ok(q) = RECENT.try_lock() else {return};
        let copy = q.clone();
        drop(q);
        for (seq,tid,label,addr) in copy {
            let name = String::from_utf8_lossy(&label);
            eprintln!("boundary28 seq={seq} tid={tid} op={} addr={addr:#x}",name.trim_end_matches(char::from(0)));
        }
    }
    static ON: AtomicBool = AtomicBool::new(false);
    static PRESENT: AtomicU64 = AtomicU64::new(0);
    static CPU: AtomicU64 = AtomicU64::new(0);
    static SITE: AtomicU64 = AtomicU64::new(0);
    static HOST: AtomicU64 = AtomicU64::new(0);
    static CALLER: AtomicU64 = AtomicU64::new(0);
    pub(super) fn selected(hash: &str) -> bool {
        matches!(hash,
            "58EF443F04F0243663F8A642DD5AE727464B32999D5C0A131228465DDDAD7485" |
            "2F7CCA5F601DC784728BAC52D053C7F7135914DBF07CCECD28A89182D77FF6DC")
    }
    pub(super) fn present(ms: u64) {
        if ON.load(Relaxed) {
            let last = PRESENT.swap(ms, Relaxed);
            if active() && (ms.saturating_sub(last) > 1500 || SEQ.load(Relaxed) >= 250000) {
                ACTIVE.store(false, Relaxed);
            }
        }
    }
    pub(crate) fn cpu(pc: u32, tid: usize) {
        if ON.load(Relaxed) {
            SITE.store(((tid as u64) << 32) | u64::from(pc), Relaxed);
            CPU.fetch_add(1, Relaxed);
        }
    }
    pub(super) fn host(name: &str, lr: u32) {
        if ON.load(Relaxed) {
            let kind = match name {
                "_pthread_mutex_lock" | "_pthread_mutex_trylock" | "_pthread_mutex_unlock" => 1,
                "_memcpy" | "_memmove" => 2,
                "_open" | "_read" | "_fopen" | "_fread" => 3,
                n if n.starts_with("_objc_msgSend") => 4,
                _ => 0,
            };
            CALLER.store((kind << 32) | u64::from(lr), Relaxed);
            HOST.fetch_add(1, Relaxed);
        }
    }
    fn due(now: u64, last: u64, previous: u64) -> bool {
        now.saturating_sub(last) >= 1000 && now.saturating_sub(previous) >= 1000
    }
    pub(super) fn start(clock: Instant, end: u64) {
        if ON.swap(true, Relaxed) { return; }
        let result = std::thread::Builder::new().name("load-observer".into()).spawn(move || {
            use std::io::Write;
            let mut dumps = 0;
            let mut prior_seq = 0;
            let mut previous = 0;
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let now = clock.elapsed().as_millis() as u64;
                if now >= end { break; }
                let last = PRESENT.load(Relaxed);
                if !due(now, last, previous) { continue; }
                if active() && dumps < 4 && now.saturating_sub(last) >= 1500 {
                    let seq = SEQ.load(Relaxed);
                    if seq != prior_seq {
                        dump();
                        prior_seq = seq;
                        dumps += 1;
                    }
                }
                previous = now;
                let site = SITE.load(Relaxed);
                let caller = CALLER.load(Relaxed);
                let _ = writeln!(std::io::stderr(),
                    "load28 ms={} last={} cpu101={} tid={} pc={:#x} host97={} kind={} lr={:#x}",
                    now, last, CPU.load(Relaxed), site >> 32, site as u32,
                    HOST.load(Relaxed), caller >> 32, caller as u32);
            }
            ON.store(false, Relaxed);
        });
        if result.is_err() { ON.store(false, Relaxed); }
    }
    #[test]
    fn phase28_load_trace_scope_and_rate() {
        assert!(selected("58EF443F04F0243663F8A642DD5AE727464B32999D5C0A131228465DDDAD7485"));
        assert!(selected("2F7CCA5F601DC784728BAC52D053C7F7135914DBF07CCECD28A89182D77FF6DC"));
        assert!(!selected("other"));
        assert!(!due(1000, 1, 0));
        assert!(due(1001, 1, 0));
        assert!(!due(1500, 1, 1001));
        assert!(!due(3000, 3001, 0));
    }
}

thread_local! {
    static ART_TRIAL: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};
    static ART28: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};
    static ART_SEEN: RefCell<std::collections::HashSet<(i32,i32,i32,i32)>> = RefCell::new(Default::default());
}
pub(crate) fn try_materials(bytes:&mut [u8]) {
    if ART_TRIAL.with(|x|x.get()) && unity_art::adapt(bytes) { ART28.with(|x|x.set(true)); }
}
pub fn art28() -> bool {ART28.with(|v| v.get())}

pub unsafe fn art_upload(g:&mut dyn GLES, w:i32,h:i32,fmt:u32,bytes:&[u8]) {
    let mut tex=0;
    g.GetIntegerv(gl::TEXTURE_BINDING_2D,&mut tex);
    if cordy_local() {unity_art::track(tex,bytes);}
    let hash=Sha256::digest(&bytes[..bytes.len().min(4096)]);
    log!("ART_UPLOAD tex={tex} {w}x{h} fmt={fmt:x} len={} hash={hash:x}",bytes.len());
}
type DrawSample = (i32,i32,Vec<u8>);
pub unsafe fn art_after(g:&mut dyn GLES, sample:Option<DrawSample>) {
    let Some((n,fb,before))=sample else {return};
    let after=sample_rgba(g);
    let mut changes=0;
    let mut pink=0;
    let mut bounds=[480,320,0,0];
    for (i,(a,b)) in before.chunks_exact(4).zip(after.chunks_exact(4)).enumerate() {
        if a==b {continue;}
        changes+=1;
        if b[0]>205 && b[1]<65 && b[2]>190 {
            pink+=1;
            let (x,y)=(i%480,319-i/480);
            bounds=[bounds[0].min(x),bounds[1].min(y),bounds[2].max(x),bounds[3].max(y)];
        }
    }
    log!("ART_DELTA n={n} fb={fb} changes={changes} pink={pink} bounds={bounds:?}");
}
unsafe fn sample_rgba(g:&mut dyn GLES)->Vec<u8> {
    let mut rgba=vec![0u8;480*320*4];
    g.ReadPixels(0,0,480,320,gl::RGBA,gl::UNSIGNED_BYTE,rgba.as_mut_ptr().cast());
    rgba
}
pub unsafe fn art_draw(g:&mut dyn GLES,n:i32)->Option<DrawSample> {
    if !art28() {return None;}
    let mut tex=0;
    g.GetIntegerv(gl::TEXTURE_BINDING_2D,&mut tex);
    let mut color=[0f32;4];
    g.GetTexEnvfv(gl::TEXTURE_ENV,gl::TEXTURE_ENV_COLOR,color.as_mut_ptr());
    let get=|g:&mut dyn GLES,p|{let mut v=0;g.GetTexEnviv(gl::TEXTURE_ENV,p,&mut v);v};
    let mode=get(g,gl::TEXTURE_ENV_MODE);
    let src=get(g,0x8580);
    let combine=get(g,0x8571);
    let pink=color==[1.,0.,1.,1.];
    if ART_SEEN.with(|s| {let mut seen=s.borrow_mut(); seen.len()<384 && seen.insert((tex,n,mode,pink as i32))}) {
        if unity_art::screen_texture(tex) {
            let mut pr=[0.;16];
            let mut mv=[0.;16];
            g.GetFloatv(gl::MODELVIEW_MATRIX,mv.as_mut_ptr());
            g.GetFloatv(gl::PROJECTION_MATRIX,pr.as_mut_ptr());
            log!("ART_SCREEN_DRAW tex={tex} n={n} mv={mv:?} pr={pr:?}");
        }
        log!("ART_DRAW tex={tex} n={n} mode={mode:x} src={src:x} combine={combine:x} color={color:?}");
        if pink && src==0x8576 && combine==0x1e01 {
            let mut vp=[0i32;4];
            let mut fb=0;
            g.GetIntegerv(gl::VIEWPORT,vp.as_mut_ptr());
            g.GetIntegerv(gl::FRAMEBUFFER_BINDING_OES,&mut fb);
            log!("ART_TARGET n={n} fb={fb} vp={vp:?}");
            if vp==[0,0,480,320] && fb==1 && g.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES)==gl::FRAMEBUFFER_COMPLETE_OES {
                return Some((n,fb,sample_rgba(g)));
            }
        }
    }
    None
}

pub(crate) mod unity_art;
