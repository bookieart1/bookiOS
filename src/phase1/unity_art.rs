//! Windows experiment. Translate a subset of Unity 3.5 GLES operations in memory.
//! Keep archive and serialized offsets intact.
use sha2::{Digest,Sha256};

thread_local! {
    static SCREEN: std::cell::RefCell<std::collections::HashSet<i32>> = Default::default();
    static FONT: std::cell::Cell<Option<i32>> = const {std::cell::Cell::new(None)};
}

pub(super) fn screen_texture(tex:i32)->bool {SCREEN.with(|s|s.borrow().contains(&tex))}

pub(super) fn track(tex:i32,data:&[u8]) {
    SCREEN.with(|s| { s.borrow_mut().remove(&tex); });
    if is_font(tex) { FONT.with(|f|f.set(None)); }
    if tex<=0 || !matches!(data.len(),65536|524288|1048576|4194304) {return;}
    let label=match format!("{:x}",Sha256::digest(data)).as_str() {
        "7b3cc03dbffa15b9733f8ee4b70d1e9ed12531b3334ca86f8387fcd12910cec6"=>"TapToBegin",
        "aa86a58608852bd1b390cc14ef207f077ca9b828799abffc93151b43c41a809e"=>"Map",
        "2de040162845a6eb365c0683bbb19731b316a4a1db5f2169be3df107713715fb"=>"HUD",
        "53d9cf0be9bfc87a48b63473e373939e9e7f4f12ac4852f111ee876516e0e0e9"=>"Controls",
        "0bdb885837867b616d35773715cbef4efa8ffac281ef2414e4bb3bddebb27a6a"=>"Tutorial",
        "2e0b08f7f73a03f4f5f86105b99d53a7fae98ef5d90d2c4a02fea0f741bef18e"=>"Settings",
        _=>return,
    };
    SCREEN.with(|s|{s.borrow_mut().insert(tex);});
    log!("ART_SCREEN {label} tex={tex}");
}

pub(super) fn is_font(tex:i32)->bool { FONT.with(|f| f.get()==Some(tex)) }

pub(crate) fn cordy_font(tex:i32, data:&[u8])->Option<Vec<u32>> {
    if is_font(tex) { FONT.with(|f| f.set(None)); }
    if tex<=0 || data.len()!=131072 ||
        format!("{:x}",Sha256::digest(data))!="cb6d6ee8f706410becd5c9bed904146474d8dfbe04039177df2b3c9f26b3f383" { return None; }
    let mut pixels=crate::image::decode_pvrtc(data,false,512,512);
    // Screen Space (Text) takes glyph coverage from green.
    for p in &mut pixels { *p=u32::from_ne_bytes([255,255,255,p.to_ne_bytes()[1]]); }
    FONT.with(|f| f.set(Some(tex)));
    log!("ART_FONT green coverage tex={tex}");
    Some(pixels)
}

fn fallback(src: &str, label: &str) -> Option<String> {
    let (decl,_) = src.split_once("SubShader")?;
    if !decl.starts_with("Shader ") {return None;}
    if matches!(label,"OffsetGlyph"|"OffsetIndicator") {
        let (prefix,programs)=src.split_once("Program \"vp\"")?;
        if !programs.contains("Program \"fp\"") || programs.contains("Pass {") {return None;}
        let marker=if label=="OffsetGlyph" {"0.3125"} else {"0.4375"};
        let mut out=format!(r#"{prefix}
 BindChannels {{ Bind "vertex", Vertex Bind "color", Color Bind "texcoord", TexCoord0 }}
 Fog {{ Mode Off }}
 SetTexture [_MainTex] {{ constantColor (0.125,0.375,0.625,{marker}) combine texture }}
 SetTexture [_MainTex] {{ constantColor [_DropOffset] combine previous * constant }}
 }}
}}
}}"#);
        if out.len()>src.len() {return None;}
        out.push_str(&" ".repeat(src.len()-out.len()));
        return Some(out);
    }
    if label=="WeightedRed" {
        let weights=shadow_vector(src)?;
        let (prefix,programs)=src.split_once("Program \"vp\"")?;
        if !programs.contains("Program \"fp\"") || programs.contains("Pass {") {return None;}
        let mut out=format!(r#"{prefix}
 BindChannels {{ Bind "vertex", Vertex Bind "color", Color Bind "texcoord", TexCoord0 }}
 Fog {{ Mode Off }}
 SetTexture [_MainTex] {{ constantColor (0.125,0.375,0.625,0.1875) combine texture }}
 SetTexture [_MainTex] {{ constantColor [{weights}] combine previous * constant }}
 }}
}}
}}"#);
        if out.len()>src.len() {return None;}
        out.push_str(&" ".repeat(src.len()-out.len()));
        return Some(out);
    }
    if label=="OffsetRedAlpha" {
        let (shift,tint)=offset_mask_uniforms(src)?;
        let mut out=format!(r#"{decl}SubShader {{
 Tags {{ "QUEUE"="Geometry+100" "IGNOREPROJECTOR"="True" "RenderType"="Transparent" }}
 Pass {{
 BindChannels {{ Bind "vertex", Vertex Bind "color", Color Bind "texcoord", TexCoord0 }}
 ZWrite Off Cull Off Fog {{ Mode Off }} Blend SrcAlpha OneMinusSrcAlpha
 SetTexture [_MainTex] {{ constantColor (0.125,0.375,0.625,0.625) combine texture * primary }}
 SetTexture [_MainTex] {{ constantColor [{shift}] combine previous * constant }}
 SetTexture [_MainTex] {{ constantColor [{tint}] combine previous * constant }}
 }}
}}
}}"#);
        if out.len()>src.len() {return None;}
        out.push_str(&" ".repeat(src.len()-out.len()));
        return Some(out);
    }
    if matches!(label,"PackedUVColor"|"PackedUVRed") {
        let (prefix,programs)=src.split_once("Program \"vp\"")?;
        if !programs.contains("Program \"fp\"") || programs.contains("Pass {") {return None;}
        let tag=if label=="PackedUVRed" {"0.9375"} else {"0.0625"};
        let mut out=format!(r#"{prefix}
 BindChannels {{ Bind "vertex", Vertex Bind "texcoord", TexCoord0 Bind "texcoord1", TexCoord1 }}
 Fog {{ Mode Off }}
 SetTexture [_MainTex] {{ constantColor (0.125,0.375,0.625,{tag}) combine texture }}
 SetTexture [_MainTex] {{ combine previous * texture }}
 }}
}}
}}"#);
        if out.len()>src.len() {return None;}
        out.push_str(&" ".repeat(src.len()-out.len()));
        return Some(out);
    }
    if label=="AddTexture" {
        // Retain the original pass name for UsePass references and keep its
        // queue, blend and depth state. Replace only the shader programs.
        let (prefix,programs)=src.split_once("Program \"vp\"")?;
        if !programs.contains("Program \"fp\"") ||
           ["SubShader","Pass {","BindChannels","Tags {"].iter().any(|s|programs.contains(s)) {return None;}
        let mut out=format!(r#"{prefix}BindChannels {{ Bind "vertex", Vertex Bind "texcoord", TexCoord }}
 Fog {{ Mode Off }}
 SetTexture [_MainTex] {{ combine texture }}
 }}
}}
}}"#);
        if out.len()>src.len() {return None;}
        out.push_str(&" ".repeat(src.len()-out.len()));
        return Some(out);
    }
    if label=="AddVertexTwice" {
        let mut out=format!(r#"{decl}Properties {{ _UnitWhite ("Unit", 2D) = "white" {{}} }}
SubShader {{
 Tags {{ "QUEUE"="Geometry+100" "IGNOREPROJECTOR"="True" "RenderType"="Transparent" }}
 Pass {{
 BindChannels {{ Bind "vertex", Vertex Bind "color", Color }}
 ZWrite Off
 Fog {{ Mode Off }}
 Blend One One
 SetTexture [_UnitWhite] {{ combine primary + primary }}
 }}
}}
}}"#);
        if out.len()>src.len() {return None;}
        out.push_str(&" ".repeat(src.len()-out.len()));
        return Some(out);
    }
    let glass=matches!(label,"RimAlpha"|"RimAdd"|"RimEight");
    if glass && decl.contains("_RimColor") {
        let (queue,tag)=if label=="RimEight" {("Transparent+1","0.5625")} else {("Transparent+6","0.8125")};
        let dst=if label=="RimAdd" {"One"} else {"OneMinusSrcAlpha"};
        let mut out=format!(r#"{decl}SubShader {{
 Tags {{ "QUEUE"="{queue}" }}
 Pass {{
 BindChannels {{ Bind "vertex", Vertex Bind "normal", Normal }}
 Blend SrcAlpha {dst}
 Color [_RimColor]
 SetTexture [_MainTex] {{ constantColor (0.1875,0.3125,0.6875,{tag}) combine constant }}
 }}
}}
}}"#);
        out=out.replace("Properties {","Properties {\n _MainTex (\"Pass\", 2D) = \"white\" {}\n");
        if out.len()>src.len(){return None;}
        out.push_str(&" ".repeat(src.len()-out.len()));
        return Some(out);
    }
    if !decl.contains("_MainTex") { return None; }
    let (queue, blend, stages) = match label {
        "DiffuseBase" => ("Geometry","","SetTexture [_MainTex] { combine texture }"),
        "OffsetDiffuseBase" => ("Geometry+40","","SetTexture [_MainTex] { combine texture }"),
        "RedCoverage" => ("Transparent+50","Blend One OneMinusSrcAlpha","SetTexture [_MainTex] { constantColor (0.125,0.375,0.625,0.25) combine texture }"),
        "ProjectedMask" => ("Geometry+25","Blend Zero OneMinusSrcColor","SetTexture [_MainTex] { constantColor (0.125,0.375,0.625,0.375) combine texture } SetTexture [_MainTex] { combine previous * texture }"),
        "GradientCloud" => ("Transparent","Blend One OneMinusSrcAlpha","SetTexture [_MainTex] { constantColor (0.125,0.375,0.625,0.5) combine texture } SetTexture [_GradientTex] { combine previous * texture }"),
        "LightmappedBase" => ("Geometry","","SetTexture [unity_Lightmap] { Matrix [unity_LightmapMatrix] constantColor (0.588235,0.588235,0.588235,1) combine texture * constant } SetTexture [_MainTex] { combine texture * previous double }"),
        "OpaqueBase" => ("Geometry","","SetTexture [_MainTex] { constantColor [_Color] combine texture * constant }"),
        "CanvasRGBA" | "CanvasGreen" | "OverlayTint" =>
            ("Overlay","Blend SrcAlpha OneMinusSrcAlpha","SetTexture [_MainTex] { combine texture }"),
        "SplitRed" =>
            ("Transparent","Blend SrcAlpha OneMinusSrcAlpha","SetTexture [_MainTex] { constantColor (0.125,0.375,0.625,0.875) combine texture * primary } SetTexture [_AlphaTex] { combine previous, texture }"),
        "MaskRed" =>
            ("Transparent","Blend SrcAlpha OneMinusSrcAlpha","SetTexture [_MainTex] { constantColor (0.125,0.375,0.625,0.75) combine primary, texture }"),
        "VertexPremul" => ("Transparent","Blend One OneMinusSrcAlpha","SetTexture [_MainTex] { combine texture * primary } SetTexture [_MainTex] { combine previous * primary alpha, previous }"),
        "VertexAlpha" | "TintAlpha" | "EmbossAlpha" =>
            ("Transparent","Blend SrcAlpha OneMinusSrcAlpha","SetTexture [_MainTex] { combine texture * primary }"),
        "ClipTexture" => ("Overlay","","SetTexture [_MainTex] { combine texture }"),
        _ => return None,
    };
    // The solid logo uses the world camera and normal depth testing. ES1
    // approximates its base pass without the view-dependent rim highlight.
    let depth = if label=="ProjectedMask" {"ZTest LEqual ZWrite Off Cull Back Offset 0, -250"} else if label=="OffsetDiffuseBase" {"ZTest LEqual ZWrite On Cull Back Offset 0, -125"} else if label=="RedCoverage" {"ZTest LEqual ZWrite Off Cull Back"} else if queue=="Geometry" {"ZTest LEqual ZWrite On Cull Back"} else {"ZTest Always ZWrite Off Cull Off"};
    let binding=if label=="ProjectedMask" {
        "BindChannels { Bind \"vertex\", Vertex Bind \"color\", Color Bind \"texcoord\", TexCoord0 Bind \"texcoord1\", TexCoord1 }"
    } else if label=="LightmappedBase" {
        "Tags { \"LIGHTMODE\"=\"VertexLM\" } BindChannels { Bind \"vertex\", Vertex Bind \"texcoord1\", TexCoord0 Bind \"texcoord\", TexCoord1 }"
    } else if stages.contains("primary") {
        "BindChannels { Bind \"vertex\", Vertex Bind \"color\", Color Bind \"texcoord\", TexCoord }"
    } else {""};
    let mut result = format!(r#"{decl}SubShader {{
 Tags {{ "QUEUE"="{queue}" }}
 Pass {{
  {binding}
  {depth}
  Fog {{ Mode Off }}
  {blend}
  {stages}
 }}
}}
}}"#);
    if result.len()>src.len() {return None;}
    result.push_str(&" ".repeat(src.len()-result.len()));
    Some(result)
}

// Only the opaque base pass of the supported shader subset. Ignore the
// title, material name, asset order and package when classifying it.
fn opaque(src:&str)->bool {
    if !src.starts_with("Shader \"") || !src.contains("!!GLES") ||
       !src.contains("_MainTex (") || !src.contains("_Color (") ||
       !src.contains("gl_ModelViewProjectionMatrix") ||
       ["SetTexture","Fallback","FallBack","_LerpTex","Blend ","ZWrite Off","AlphaTest",
        "Transparent","Discard","discard","Cull Off","ZTest Always"].iter().any(|s|src.contains(s)) {return false;}
    src.contains("_Color * texture2D(_MainTex, uv)") ||
    src.contains("texture2D (_MainTex, xlv_TEXCOORD0) * _Color") ||
    src.contains("texture2D (_MainTex, xlv_TEXCOORD0).xyz * _Color.xyz")
}

fn le(data:&[u8],offset:usize)->Option<usize> {
    Some(u32::from_le_bytes(data.get(offset..offset.checked_add(4)?)?.try_into().ok()?) as usize)
}

fn operation(src:&str)->Option<&'static str> {
    if !src.starts_with("Shader \"") || !src.contains("!!GLES") ||
        ["SetTexture","Fallback","FallBack","discard","AlphaTest","GrabPass","UsePass","Stencil"]
            .iter().any(|s|src.contains(s)) {return None;}
    if src.contains("_DropOffset (") {
        let c=src.split_whitespace().collect::<String>();
        if ["gl_ModelViewProjectionMatrix*_glesVertex","_glesMultiTexCoord0.xy+_DropOffset","xlv_TEXCOORD0=_glesMultiTexCoord0.xy","tmpvar_1=texture2D(_MainTex,xlv_TEXCOORD0);","texture2D(_MainTex,xlv_TEXCOORD1).w","ZWriteOff","gl_FragData[0]=tmpvar_2;"].iter().all(|s|c.contains(s)) {
            if c.contains("BlendSrcAlphaOneMinusSrcAlpha") && c.contains("_glesColor.xyz") && c.contains("tmpvar_1.w+(xlv_COLOR0*(1.0-tmpvar_1.w))") && c.contains("max(tmpvar_1.w,texture2D(_MainTex,xlv_TEXCOORD1).w)") {return Some("OffsetGlyph");}
            if c.contains("BlendOneSrcAlpha") && c.contains("_glesColor*_glesColor.w") && c.contains("xlv_COLOR0.xyz*tmpvar_1.w") && c.contains("(1.0-(xlv_COLOR0.w*tmpvar_1.w))*(1.0-(xlv_COLOR0.w*texture2D(_MainTex,xlv_TEXCOORD1).w))") {return Some("OffsetIndicator");}
        }
    }
    if let Some(op)=surface_operation(src) {return Some(op);}
    if opaque(src) {return Some("OpaqueBase");}
    if src.starts_with("Shader \"") && src.contains("!!GLES") &&
        src.contains("ZTest Always") && src.contains("ZWrite Off") &&
        src.contains("Blend One OneMinusSrcAlpha") && !src.contains("SetTexture") &&
        src.contains("_GradientTex (") && src.contains("texture2D (_GradientTex, xlv_TEXCOORD2).w") &&
        src.contains("tmpvar_1.w + tmpvar_2.w") && src.contains("tmpvar_1.w * tmpvar_2.w")
        {return Some("GradientCloud");}
    if !src.starts_with("Shader \"") || !["!!GLES","Blend SrcAlpha OneMinusSrcAlpha","ZWrite Off","Cull Off",
        "gl_ModelViewProjectionMatrix","_MainTex (","_glesColor"].iter().all(|s|src.contains(s)) ||
        ["SetTexture","Fallback","FallBack","discard","AlphaTest"].iter().any(|s|src.contains(s)) {return None;}
    if src.contains("= texture2D (_AlphaTex, xlv_TEXCOORD0).x;") &&
       src.contains("= texture2D (_MainTex, xlv_TEXCOORD0).xyz;") &&
       src.contains("* xlv_COLOR0)") && src.contains("_AlphaTex (") {return Some("SplitRed");}
    if src.contains("= texture2D (_MainTex, xlv_TEXCOORD0).x;") &&
       src.contains("xlv_TEXCOORD1 = _glesColor;") && src.contains(".xyz = xlv_TEXCOORD1.xyz;") {return Some("MaskRed");}
    None
}

pub(crate) fn adapt(bytes:&mut [u8])->bool {
    let mut changed=false;
    if bytes.len()<44 || bytes[8..12]!=9u32.to_be_bytes() || bytes[16..20]!=[0;4] ||
        &bytes[20..24]!=b"3.5." || bytes[32..40]!=[0;8] ||
        u32::from_be_bytes(bytes[4..8].try_into().unwrap()) as usize!=bytes.len() {return false;}
    let base=u32::from_be_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let count=le(bytes,40).unwrap();
    if count>100000 || 44+20*count>base || base>bytes.len() {return false;}
    for i in 0..count {
        let row=44+i*20;
        if le(bytes,row+12)!=Some(48) || le(bytes,row+16)!=Some(48) {continue;}
        let Some(start)=base.checked_add(le(bytes,row+4).unwrap()) else {continue};
        let Some(end)=start.checked_add(le(bytes,row+8).unwrap()) else {continue};
        let Some(obj)=bytes.get_mut(start..end) else {continue};
        let Some(n)=le(obj,0).filter(|&n|n<=512) else {continue};
        let off=4+n.next_multiple_of(4);
        let Some(len)=le(obj,off).filter(|&l|(256..=131072).contains(&l)) else {continue};
        let Some(data)=obj.get_mut(off+4..off+4+len) else {continue};
        let Ok(src)=std::str::from_utf8(data) else {continue};
        if let Some(op)=operation(src) {
            if let Some(text)=fallback(src,op) {
                changed=true;
                data.copy_from_slice(text.as_bytes());
                log!("ART_OPERATION {op} offset={} len={len}",start+off+4);
            }
        }
    }
    changed
}

#[test]
fn phase28_opaque_recognizes_math_and_keeps_supported_passes() {
    let s="Shader \"any\" { Properties { _MainTex ( _Color ( } SubShader { !!GLES gl_ModelViewProjectionMatrix _Color * texture2D(_MainTex, uv) } }";
    assert!(opaque(s));
    for extra in ["SetTexture","Blend One One","ZWrite Off","Fallback","_LerpTex"] {
        assert!(!opaque(&format!("{s} {extra}")));
    }
    let mut b=[0u8;64];
    b[4..8].copy_from_slice(&64u32.to_be_bytes());
    b[8..12].copy_from_slice(&9u32.to_be_bytes());
    b[12..16].copy_from_slice(&64u32.to_be_bytes());
    b[20..24].copy_from_slice(b"3.5.");
    b[40..44].copy_from_slice(&1u32.to_le_bytes());
    b[48..52].copy_from_slice(&u32::MAX.to_le_bytes());
    b[56..60].copy_from_slice(&48u32.to_le_bytes());
    b[60..64].copy_from_slice(&48u32.to_le_bytes());
    let before=b;
    adapt(&mut b);
    assert_eq!(b,before);
}

#[test]
fn phase28_unity_art_logo_keeps_depth() {
    let src=format!("Shader \"logo\" {{ Properties {{ _MainTex _Color }} SubShader {}", " ".repeat(600));
    let result=fallback(&src,"OpaqueBase").unwrap();
    assert_eq!(src.len(),result.len());
    assert!(result.contains("ZTest LEqual ZWrite On Cull Back"));
    assert!(result.contains("constantColor [_Color]"));
    assert!(!result.contains("ZTest Always"));
}


// Match the compiled vertex and fragment operations independently of asset
// names, paths, byte offsets and the application's identity. These are
// base-pass approximations. Preserve existing fixed-function implementations.
fn shadow_vector(src:&str)->Option<&str> {
    let vertex=src.split_once("#ifdef VERTEX")?.1.split_once("#endif")?.0;
    let mut names=vertex.lines().filter_map(|line|line.trim().strip_prefix("uniform highp vec4 ")?.strip_suffix(';'));
    let name=names.next()?;
    if names.next().is_some() || name.is_empty() || name.len()>128 ||
        !name.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'_') {return None;}
    Some(name)
}

fn offset_mask_uniforms(src:&str)->Option<(&str,&str)> {
    fn uniform(stage:&str)->Option<&str> {
        let mut names=stage.lines().filter_map(|line|{
            let mut words=line.split_whitespace();
            if words.next()!=Some("uniform") {return None;}
            let ty=words.next()?;
            if (if matches!(ty,"lowp"|"mediump"|"highp") {words.next()?} else {ty})!="vec3" {return None;}
            let name=words.next()?.strip_suffix(';')?;
            (!name.is_empty() && name.len()<128 && name.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'_')).then_some(name)
        });
        let name=names.next()?;
        names.next().is_none().then_some(name)
    }
    let (vertex,fragment)=src.split_once("#ifdef FRAGMENT")?;
    Some((uniform(vertex)?,uniform(fragment)?))
}

fn surface_operation(src:&str)->Option<&'static str> {
    let (_,body)=src.split_once("SubShader")?;
    let compact:String=body.lines().map(|l|l.split("//").next().unwrap_or(""))
        .flat_map(|l|l.chars().filter(|c|!c.is_ascii_whitespace())).collect();
    let has=|patterns:&[&str]|patterns.iter().all(|p|compact.contains(p));
    if has(&["ZWriteOffBlendOneOneMinusSrcAlphaOffset0,-250",
        "tmpvar_3=(tmpvar_2*vec3(1.0,0.9,0.8));","tmpvar_1.xyz=tmpvar_3;",
        "tmpvar_4=(0.75*(1.0-tmpvar_2));","tmpvar_1.w=tmpvar_4;",
        "gl_ModelViewProjectionMatrix*_glesVertex","xlv_TEXCOORD0=_glesMultiTexCoord0.xy;",
        "xlv_TEXCOORD1=tmpvar_1;","gl_FragData[0]=(xlv_TEXCOORD1*texture2D(_MainTex,xlv_TEXCOORD0).x);"]) {
        if let Some(name)=shadow_vector(src) {
            if compact.contains(&format!("tmpvar_2=dot(_glesColor,{name});")) {return Some("WeightedRed");}
        }
    }
    let alpha=has(&["BlendSrcAlphaOneMinusSrcAlpha"]);
    if has(&["ZWriteOff","c.yw=fract(_glesMultiTexCoord1.xy);","c.xz=(_glesMultiTexCoord1.xy-c.yw);",
        "c*vec4(0.000488281,2.0,0.000488281,2.0)","xlv_TEXCOORD0=_glesMultiTexCoord0.xy;",
        "gl_ModelViewProjectionMatrix*_glesVertex","xlv_COLOR0=tmpvar_1;"]) {
        if alpha && has(&["gl_FragData[0]=(texture2D(_MainTex,xlv_TEXCOORD0)*xlv_COLOR0);"]) {return Some("PackedUVColor");}
        if has(&["BlendZeroOneMinusSrcColor","gl_FragData[0]=(texture2D(_MainTex,xlv_TEXCOORD0).x*xlv_COLOR0);"]) {return Some("PackedUVRed");}
    }
    if alpha && has(&["ZWriteOffCullOff","\"QUEUE\"=\"Geometry+100\"","gl_ModelViewProjectionMatrix*_glesVertex",
        "=_glesColor.w;","=_glesMultiTexCoord0.y;","colour.w=(texture2D(_MainTex,xlv_TEXCOORD0)*xlv_COLOR).x;"]) {
        if let Some((shift,tint))=offset_mask_uniforms(src) {
            if compact.contains(&format!("_glesMultiTexCoord0.x-dot({shift},_glesColor.xyz)")) &&
                compact.contains(&format!("colour.xyz={tint};")) {return Some("OffsetRedAlpha");}
        }
    }
    if src.contains("_MainTex (") && has(&["ZWriteOffBlendOneOneProgram",
        "gl_Position=(gl_ModelViewProjectionMatrix*_glesVertex);",
        "xlv_TEXCOORD0=_glesMultiTexCoord0.xy;",
        "gl_FragData[0]=texture2D(_MainTex,xlv_TEXCOORD0);"]) &&
        compact.matches("gl_FragData[").count()==1 &&
        compact.matches("gl_Position=").count()==1 {
        return Some("AddTexture");
    }
    if !src.contains("Properties") && !compact.contains("texture2D(") &&
        has(&["\"QUEUE\"=\"Geometry+100\"","ZWriteOffBlendOneOneProgram",
              "tmpvar_2=(_glesColor+_glesColor);","tmpvar_1=tmpvar_2;",
              "gl_Position=(gl_ModelViewProjectionMatrix*_glesVertex);",
              "xlv_TEXCOORD=tmpvar_1;","gl_FragData[0]=xlv_TEXCOORD;"]) {
        return Some("AddVertexTwice");
    }
    // Recover only diffuse albedo from opaque specular pairs. The ES1 base
    // does not reproduce per-vertex highlights or projected illumination.
    if src.contains("_MainTex (") && src.contains("_GlossTex (") &&
        !["Blend","ZWriteOff","CullOff","ZTestAlways","unity_Lightmap"].iter().any(|s|compact.contains(s)) &&
        has(&["gl_ModelViewProjectionMatrix","_glesMultiTexCoord0.xy","texture2D(_MainTex,xlv_TEXCOORD0).xyz",
             "texture2D(_GlossTex,xlv_TEXCOORD0).xyz*xlv_COLOR0.w","xlv_COLOR0.xyz"]) {
        if has(&["Offset0,-125","lightmapScale*texture2D(_Lightmap,xlv_TEXCOORD1).xyz",
                 "texture2D(_MainTex,xlv_TEXCOORD0).xyz*xlv_COLOR0.xyz"]) {
            return Some("OffsetDiffuseBase");
        }
        if !compact.contains("Offset") && has(&[".xyz+(texture2D(_GlossTex,", "))*xlv_COLOR0.xyz)"]) {
            return Some("DiffuseBase");
        }
    }
    let premul=has(&["BlendOneOneMinusSrcAlpha"]);
    if alpha && has(&["gl_ModelViewProjectionMatrix*vec4(gl_Normal,0.0)","-normalize(nrml).z",
        "rim2=(1.0-rim*rim)*0.75+pow(rim*rim,8.0);","gl_FragColor=rim2*_RimColor;"]) {
        return Some("RimEight");
    }
    if has(&["gl_ModelViewProjectionMatrix","normal.x+=1.0/6.0;","-normalize(nrml).z",
        "pow(rim*rim,16.0)","gl_FragColor=rim2*_RimColor;"]) {
        if alpha {return Some("RimAlpha");}
        if has(&["BlendSrcAlphaOneProgram","sin("]) {return Some("RimAdd");}
    }
    // Use the secondary UV and built-in lightmap transform. The gloss
    // variant also needs a view-dependent highlight beyond this base pass.
    if src.contains("_MainTex (") && !["Blend","ZWriteOff","CullOff","ZTestAlways"].iter().any(|x|compact.contains(x))
        && has(&["gl_ModelViewProjectionMatrix","_glesMultiTexCoord0.xy",
            "_glesMultiTexCoord1.xy*unity_LightmapST.xy)+unity_LightmapST.zw",
            "texture2D(_MainTex,xlv_TEXCOORD0).xyz","texture2D(unity_Lightmap,xlv_TEXCOORD1).xyz"]) &&
        (has(&[".xyz*0.588235)*(2.0*texture2D(unity_Lightmap,xlv_TEXCOORD1).xyz)"]) ||
         has(&["texture2D(_GlossTex,xlv_TEXCOORD0).xyz","texture2D(unity_Lightmap,xlv_TEXCOORD1).xyz*1.17647"])) {
        return Some("LightmappedBase");
    }
    if !src.contains("_MainTex (") || !has(&["ZWriteOff"]) {return None;}
    if alpha && has(&["CullOff","ZTestFalse","rot*","canvas","gl_Vertex"]) {
        if has(&["tmp.w=tmp.w*texture2D(_MainTex,uv).y;","_Object2World*gl_Vertex"]) {return Some("CanvasGreen");}
        if has(&["gl_Position=rot*canvas*gl_Vertex;","gl_FragColor=color*texture2D(_MainTex,uv);"]) {return Some("CanvasRGBA");}
    }
    if has(&["BlendZeroOneMinusSrcColor","Offset0,-250","gl_ModelViewProjectionMatrix*_glesVertex",
        "xlv_COLOR0=_glesColor;","xlv_TEXCOORD0=_glesMultiTexCoord0.xy;","xlv_TEXCOORD1=_glesMultiTexCoord1.xy;",
        "mix(texture2D(_MainTex,xlv_TEXCOORD0).x,texture2D(_MainTex,xlv_TEXCOORD1).x,xlv_COLOR0.w)*xlv_COLOR0.xyz"]) {
        return Some("ProjectedMask");
    }
    if premul && has(&["gl_ModelViewProjectionMatrix*_glesVertex","xlv_TEXCOORD0=_glesMultiTexCoord0.xy;",
        "gl_FragData[0]=texture2D(_MainTex,xlv_TEXCOORD0).xxxx;","\"QUEUE\"=\"Transparent+50\""]) {
        return Some("RedCoverage");
    }
    if !has(&["ZTestAlways"]) && !(alpha || premul) {return None;}
    if has(&["ZTestAlways","CullOff","_glesVertex.xz*2.0","vec2(0.5,1.0)",
            "gl_FragData[0]=texture2D(_MainTex,xlv_TEXCOORD0);"]) && !compact.contains("Blend") {
        return Some("ClipTexture");
    }
    if !has(&["gl_ModelViewProjectionMatrix*_glesVertex","texture2D(_MainTex,xlv_TEXCOORD0)"]) {return None;}
    if premul && has(&["ZTestAlways","_Color*_glesColor.w","texture2D(_MainTex,xlv_TEXCOORD1).w-",
            "xlv_COLOR0.w*"]) {return Some("EmbossAlpha");}
    if !has(&["CullOff"]) {return None;}
    if has(&["_glesColor","gl_FragData[0]=(xlv_TEXCOORD1*texture2D(_MainTex,xlv_TEXCOORD0));"]) {
        if premul && has(&["_glesColor.xyz*_glesColor.w","=_glesColor.w;"]) {return Some("VertexPremul");}
        if alpha && has(&["_glesColor*_TintColor"]) {return Some("VertexAlpha");}
    }
    if alpha && has(&["ZTestAlways"]) {
        if has(&["_Color.w*_glesColor.w","texture2D(_MainTex,xlv_TEXCOORD0).w*xlv_COLOR0.w"]) {return Some("TintAlpha");}
        if has(&["gl_FragData[0]=(texture2D(_MainTex,xlv_TEXCOORD0)*_Color);"]) {return Some("OverlayTint");}
    }
    None
}

#[test]
fn phase28_translate_by_operation_not_identity() {
    let body=r#" { Properties { _MainTex ("", 2D) = "white" {} } SubShader {
        ZTest Always ZWrite Off Cull Off Blend SrcAlpha OneMinusSrcAlpha
        !!GLES gl_Position = (gl_ModelViewProjectionMatrix * _glesVertex);
        gl_FragData[0] = (texture2D (_MainTex, xlv_TEXCOORD0) * _Color); } }"#;
    for name in ["a","Some other material"] {
        let src=format!("Shader \"{name}\" {body}{}", " ".repeat(500));
        assert_eq!(operation(&src),Some("OverlayTint"));
        assert_eq!(fallback(&src,operation(&src).unwrap()).unwrap().len(),src.len());
        for bad in ["SetTexture","Stencil","Fallback","discard"] {
            assert_eq!(operation(&format!("{src} {bad}")),None);
        }
        assert_eq!(operation(&src.replace("* _Color","+ _Color")),None);
    }
}

#[test]
fn phase28_premultiplied_vertex_requires_alpha_product() {
    let src=r#"Shader "effect" { Properties { _MainTex ("", 2D) = "white" {} } SubShader {
        ZWrite Off Cull Off Blend One OneMinusSrcAlpha !!GLES
        gl_Position = (gl_ModelViewProjectionMatrix * _glesVertex);
        rgb = _glesColor.xyz * _glesColor.w; opacity = _glesColor.w;
        gl_FragData[0] = (xlv_TEXCOORD1 * texture2D (_MainTex, xlv_TEXCOORD0)); } }"#;
    assert_eq!(operation(src), Some("VertexPremul"));
    assert_eq!(operation(&src.replace("* _glesColor.w", "* 1.0")), None);
    assert_eq!(operation(&src.replace("Blend One","Blend SrcAlpha")), None);
}

#[test]
fn phase28_rim_response_uses_normal_and_exponent() {
    let src=r#"Shader "surface" { Properties { _RimColor ("", Color) = (0,0,0,1) }
        SubShader { Blend SrcAlpha OneMinusSrcAlpha !!GLES
        nrml=(gl_ModelViewProjectionMatrix * vec4(gl_Normal, 0.0)).xyz;
        float rim=-normalize(nrml).z;
        float rim2=(1.0-rim*rim)*0.75 + pow(rim*rim,8.0);
        gl_FragColor = rim2 * _RimColor; } }"#;
    assert_eq!(operation(src),Some("RimEight"));
    assert_eq!(operation(&src.replace("8.0","5.0")),None);
    assert_eq!(operation(&src.replace("gl_Normal","gl_Vertex")),None);
    let out=fallback(&format!("{src}{}", " ".repeat(600)),"RimEight").unwrap();
    assert!(out.contains("Transparent+1") && out.contains("0.5625"));
}

#[test]
fn phase28_lightmap_keeps_independent_uvs() {
    let src=r#"Shader "surface" { Properties { _MainTex ("", 2D) = "white" {} }
        SubShader { !!GLES gl_ModelViewProjectionMatrix _glesMultiTexCoord0.xy
        uv = ((_glesMultiTexCoord1.xy * unity_LightmapST.xy) + unity_LightmapST.zw);
        col = ((texture2D (_MainTex, xlv_TEXCOORD0).xyz * 0.588235) * (2.0 * texture2D (unity_Lightmap, xlv_TEXCOORD1).xyz)); } }"#;
    assert_eq!(operation(src), Some("LightmappedBase"));
    for bad in [src.replace("Coord1.xy","Coord0.xy"),src.replace("0.588235","1.0"),format!("{src} Blend One One")] {
        assert_eq!(operation(&bad), None);
    }
    let pass=fallback(&format!("{src}{}", " ".repeat(600)),"LightmappedBase").unwrap();
    assert!(pass.contains("unity_LightmapMatrix") && pass.contains("texcoord1\", TexCoord0"));
    assert!(pass.contains(r#""LIGHTMODE"="VertexLM""#));
}

#[test]
fn phase28_red_coverage_replicates_single_channel_only() {
    let s=r#"Shader "coverage" { Properties { _MainTex ("", 2D) = "white" {} }
        SubShader { Tags { "QUEUE"="Transparent+50" } ZWrite Off Blend One OneMinusSrcAlpha !!GLES
        gl_Position=(gl_ModelViewProjectionMatrix*_glesVertex); xlv_TEXCOORD0=_glesMultiTexCoord0.xy;
        gl_FragData[0]=texture2D(_MainTex,xlv_TEXCOORD0).xxxx; } }"#;
    assert_eq!(operation(s),Some("RedCoverage"));
    assert_eq!(operation(&s.replace(".xxxx",".xyzw")),None);
    assert_eq!(operation(&s.replace("Blend One","Blend SrcAlpha")),None);
}

#[test]
fn phase28_additive_preserves_named_pass_and_queue() {
    let src=r#"Shader "any" { Properties { _MainTex ("", 2D) = "white" {} }
SubShader { Tags { "QUEUE"="Geometry+10" } Pass { Name "MY_PASS"
 ZWrite Off Blend One One
 Program "vp" { "!!GLES gl_Position=(gl_ModelViewProjectionMatrix*_glesVertex);
 xlv_TEXCOORD0=_glesMultiTexCoord0.xy;
 gl_FragData[0]=texture2D(_MainTex,xlv_TEXCOORD0);" }
 Program "fp" {} } } }"#;
    let out=fallback(src,operation(src).unwrap()).unwrap();
    assert_eq!(out.len(),src.len());
    assert!(out.contains("MY_PASS") && out.contains("Geometry+10") && out.contains("combine texture"));
    assert_eq!(operation(&src.replace("One One","One OneMinusSrcAlpha")),None);
    assert!(fallback(&format!("{src} Pass {{ }}"),"AddTexture").is_none());
}

#[test]
fn phase28_offset_uniforms_require_one_vector_per_stage() {
    let s="uniform mediump vec3 drift;\n#ifdef FRAGMENT\nuniform lowp vec3 shade;\n";
    assert_eq!(offset_mask_uniforms(s),Some(("drift","shade")));
    assert_eq!(offset_mask_uniforms(&s.replace("drift","x]")),None);
    assert_eq!(offset_mask_uniforms(&format!("{s}uniform vec3 extra;")),None);
}

#[test]
fn phase28_packed_uv_color_preserves_pass_and_blend() {
    let s=r#"Shader "any" { Properties { _MainTex ("",2D)="white" {} } SubShader { Pass { Name "BASE"
    ZWrite Off Blend SrcAlpha OneMinusSrcAlpha Program "vp" { "!!GLES
    c.yw=fract(_glesMultiTexCoord1.xy);c.xz=(_glesMultiTexCoord1.xy-c.yw);
    tmpvar_1=c*vec4(0.000488281,2.0,0.000488281,2.0);
    gl_Position=gl_ModelViewProjectionMatrix*_glesVertex;
    xlv_TEXCOORD0=_glesMultiTexCoord0.xy;xlv_COLOR0=tmpvar_1;
    gl_FragData[0]=(texture2D(_MainTex,xlv_TEXCOORD0)*xlv_COLOR0);" } Program "fp" {} } } }"#;
    assert_eq!(operation(s),Some("PackedUVColor"));
    assert_eq!(operation(&s.replace("0.000488281","0.005")),None);
    let pass=fallback(s,"PackedUVColor").unwrap();
    assert!(pass.contains("BASE") && pass.contains("Blend SrcAlpha OneMinusSrcAlpha"));
    assert_eq!(pass.len(),s.len());
}

#[test]
fn phase28_shadow_vector_is_unique_and_bound() {
    let src="#ifdef VERTEX\nuniform highp vec4 weights;\n#endif";
    assert_eq!(shadow_vector(src),Some("weights"));
    assert_eq!(shadow_vector(&src.replace("weights","weights]")),None);
    assert_eq!(shadow_vector(&src.replace("#endif","uniform highp vec4 next;\n#endif")),None);
}
