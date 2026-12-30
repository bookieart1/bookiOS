// Phase 2 framework fixtures. Exercise real guest dispatch and autorelease pools.
use crate::frameworks::foundation::{ns_data, ns_string::get_static_str};
use crate::objc::{id, msg, msg_class, nil, release, retain};
use crate::Environment;

fn guest() -> Environment {
    let mut e = Environment::new_fake_for_test_with_thread();
    e.bundle.set_fake_identity_for_test();
    let stack = e.mem.alloc(0x10000);
    e.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    e
}
fn archive(env: &mut Environment, bytes: &[u8]) -> id {
    use plist::{Dictionary, Uid, Value};
    let mut fields = Dictionary::new();
    fields.insert("$version".into(), Value::Integer(100000i64.into()));
    fields.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
    fields.insert(
        "$objects".into(),
        Value::Array(vec![
            Value::String("$null".into()),
            Value::Data(bytes.to_vec()),
        ]),
    );
    let mut top = Dictionary::new();
    top.insert("root".into(), Value::Uid(Uid::new(1)));
    top.insert("again".into(), Value::Uid(Uid::new(1)));
    fields.insert("$top".into(), Value::Dictionary(top));
    let mut encoded = Vec::new();
    plist::to_writer_binary(&mut encoded, &Value::Dictionary(fields)).unwrap();
    let len = encoded.len() as u32;
    let ptr = env.mem.alloc(len);
    env.mem
        .bytes_at_mut(ptr.cast(), len)
        .copy_from_slice(&encoded);
    let data: id = msg_class![env;NSData alloc];
    msg![env;data initWithBytesNoCopy:ptr length:len]
}
#[test]
fn phase2_keyed_data_alias_lifetime() {
    let env = &mut guest();
    for bytes in [&[0xb7, 0xb0, 0x4c, 0xc3, 0, 255][..], &[][..]] {
        let pool: id = msg_class![env;NSAutoreleasePool new];
        let data = archive(env, bytes);
        let coder: id = msg_class![env;NSKeyedUnarchiver alloc];
        let coder: id = msg![env;coder initForReadingWithData:data];
        release(env, data);
        let root = get_static_str(env, "root");
        let alias = get_static_str(env, "again");
        let a: id = msg![env;coder decodeObjectForKey:root];
        let b: id = msg![env;coder decodeObjectForKey:alias];
        assert_ne!(a, nil);
        assert_eq!(a, b);
        assert_eq!(ns_data::to_rust_slice(env, a), bytes);
        let mutable = env
            .objc
            .register_host_selector("mutableBytes".into(), &mut env.mem);
        let writable: bool = msg![env;a respondsToSelector:mutable];
        assert!(!writable);
        retain(env, a);
        release(env, coder);
        release(env, pool);
        assert_eq!(ns_data::to_rust_slice(env, a), bytes);
        assert_eq!(env.objc.get_refcount(a).get(), 1);
        release(env, a);
        assert!(env.objc.get_host_object(a).is_none());
    }
}
#[test]
fn phase2_keyed_data_convenience() {
    let env = &mut guest();
    let pool: id = msg_class![env;NSAutoreleasePool new];
    let data = archive(env, &[0, 1, 2, 255]);
    let a: id = msg_class![env;NSKeyedUnarchiver unarchiveObjectWithData:data];
    release(env, data);
    retain(env, a);
    release(env, pool);
    assert_eq!(ns_data::to_rust_slice(env, a), &[0, 1, 2, 255]);
    release(env, a);
    assert!(env.objc.get_host_object(a).is_none());
}
#[test]
fn phase2_location_unavailable() {
    let env = &mut guest();
    let manager: id = msg_class![env;CLLocationManager new];
    let legacy: bool = msg![env;manager locationServicesEnabled];
    let modern: bool = msg_class![env;CLLocationManager locationServicesEnabled];
    assert!(!legacy && !modern);
    release(env, manager);
}
#[test]
fn phase2_application_actions() {
    let env = &mut guest();
    let pool: id = msg_class![env;NSAutoreleasePool new];
    let app: id = msg_class![env;UIApplication new];
    let parent: id = msg_class![env;UIView new];
    let child: id = msg_class![env;UIView new];
    let zero = env
        .objc
        .register_host_selector("removeFromSuperview".into(), &mut env.mem);
    let one = env
        .objc
        .register_host_selector("addSubview:".into(), &mut env.mem);
    let two = env
        .objc
        .register_host_selector("setObject:forKey:".into(), &mut env.mem);
    let dict: id = msg_class![env;NSMutableDictionary new];
    let key = get_static_str(env, "event");
    let ok: bool = msg![env;app sendAction:one to:parent from:child forEvent:nil];
    assert!(ok);
    let seen: id = msg![env;child superview];
    assert_eq!(seen, parent);
    let ok: bool = msg![env;app sendAction:two to:dict from:child forEvent:key];
    assert!(ok);
    let seen: id = msg![env;dict objectForKey:key];
    assert_eq!(seen, child);
    let ok: bool = msg![env;app sendAction:zero to:child from:nil forEvent:nil];
    assert!(ok);
    let seen: id = msg![env;child superview];
    assert_eq!(seen, nil);
    let missing = env
        .objc
        .register_host_selector("phase2Missing".into(), &mut env.mem);
    let ok: bool = msg![env;app sendAction:missing to:nil from:nil forEvent:nil];
    assert!(!ok);
    let ok: bool = msg![env;app sendAction:missing to:child from:parent forEvent:nil];
    assert!(!ok);
    for obj in [dict, child, parent, pool] {
        release(env, obj);
    }
}
#[test]
fn phase2_application_responder_chain() {
    let env = &mut guest();
    let pool: id = msg_class![env;NSAutoreleasePool new];
    let app: id = msg_class![env;UIApplication new];
    let window: id = msg_class![env;UIWindow new];
    let child: id = msg_class![env;UIView new];
    () = msg![env; window addSubview:child];
    () = msg![env; window makeKeyAndVisible];
    let sel = env
        .objc
        .register_host_selector("addSubview:".into(), &mut env.mem);
    let sender: id = msg_class![env; UIView new];
    let ok: bool = msg![env;app sendAction:sel to:nil from:sender forEvent:nil];
    assert!(ok);
    let seen: id = msg![env;sender superview];
    assert_eq!(seen, window);
    for obj in [sender, child, window, pool] {
        release(env, obj);
    }
}
#[test]
fn phase2_localization_tables() {
    let mut e = guest();
    let root = std::env::temp_dir().join(format!(
        "idared-phase2-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    for (path, value) in [("A.bundle", "A"), ("B.bundle", "B")] {
        let dir = root.join(path);
        std::fs::create_dir(&dir).unwrap();
        let mut table = plist::Dictionary::new();
        table.insert("INTRO_".into(), plist::Value::String(value.into()));
        plist::to_file_xml(dir.join("Localizable.strings"), &table).unwrap();
        if value == "B" {
            plist::to_file_xml(dir.join("Special.strings"), &table).unwrap();
        }
    }
    e.options.preferred_languages = Some(vec!["en".to_owned()]);
    *e.fs = crate::fs::Fs::new_fake_fs_with_writable_host_root(&root);
    let env = &mut e;
    let pool: id = msg_class![env;NSAutoreleasePool new];
    let path = get_static_str(env, "/A.bundle");
    let a: id = msg_class![env; NSBundle bundleWithPath:path];
    let path = get_static_str(env, "/B.bundle");
    let b: id = msg_class![env; NSBundle bundleWithPath:path];
    assert_ne!(a, nil);
    assert_ne!(b, nil);
    assert_ne!(a, b);
    let k = get_static_str(env, "INTRO_");
    let fallback = get_static_str(env, "fallback");
    let table = get_static_str(env, "Special");
    for (bundle, name, value) in [
        (a, nil, "A"),
        (b, nil, "B"),
        (a, table, "fallback"),
        (b, table, "B"),
        (a, nil, "A"),
    ] {
        let result: id = msg![env;bundle localizedStringForKey:k value:fallback table:name];
        assert_eq!(
            crate::frameworks::foundation::ns_string::to_rust_string(env, result).as_ref(),
            value
        );
    }
    release(env, pool);
    for file in [
        "A.bundle/Localizable.strings",
        "B.bundle/Localizable.strings",
        "B.bundle/Special.strings",
    ] {
        std::fs::remove_file(root.join(file)).unwrap();
    }
    for dir in ["A.bundle", "B.bundle"] {
        std::fs::remove_dir(root.join(dir)).unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}

#[cfg(target_os = "windows")]
#[test]
fn phase2_gl_late_check_can_report_complete_after_invalid_clear() {
    use crate::gles::gles11_raw::*;
    let mut env = guest();
    env.window = Some(Box::new(crate::window::Window::new(
        "Phase2 - compositor attribution",
        None,
        None,
        &env.options,
    )));
    let mut g = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
    unsafe {
        let mut fb = 0;
        g.GenFramebuffersOES(1, &mut fb);
        for check_early in [false, true] {
            g.BindFramebufferOES(FRAMEBUFFER_OES, fb);
            assert_ne!(
                g.CheckFramebufferStatusOES(FRAMEBUFFER_OES),
                FRAMEBUFFER_COMPLETE_OES
            );
            assert_eq!(g.GetError(), NO_ERROR);
            g.Clear(COLOR_BUFFER_BIT);
            if check_early {
                assert_eq!(g.GetError(), 0x0506);
            }
            g.BindFramebufferOES(FRAMEBUFFER_OES, 0);
            assert_eq!(g.GetError(), if check_early { NO_ERROR } else { 0x0506 });
            assert_eq!(
                g.CheckFramebufferStatusOES(FRAMEBUFFER_OES),
                FRAMEBUFFER_COMPLETE_OES
            );
            assert_eq!(g.GetError(), NO_ERROR);
        }
        g.DeleteFramebuffersOES(1, &fb);
    }
}

#[test]
fn phase2_text_field_committed_string() {
    use crate::frameworks::foundation::ns_string::to_rust_string;
    use crate::frameworks::uikit::ui_view::ui_control::ui_text_field::{
        handle_backspace, handle_text,
    };
    let env = &mut guest();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let field: id = msg_class![env; UITextField new];
    for (chunk, expected) in [
        ("E", "E"),
        ("van", "Evan"),
        ("", "Evan"),
        ("\u{1fa90}", "Evan\u{1fa90}"),
    ] {
        let inner: id = msg_class![env; NSAutoreleasePool new];
        handle_text(env, field, chunk.into());
        release(env, inner);
        let text: id = msg![env;field text];
        assert_eq!(to_rust_string(env, text), expected);
    }
    handle_backspace(env, field);
    let text: id = msg![env;field text];
    assert_eq!(to_rust_string(env, text), "Evan");
    release(env, field);
    release(env, pool);
}

#[test]
fn phase2_name_encoding_includes_complete_terminator() {
    use crate::frameworks::foundation::ns_string::*;
    use crate::mem::ConstPtr;
    let env = &mut guest();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let name = get_static_str(env, "A\u{1fa90}");
    let little: &[u8] = &[65, 0, 62, 216, 144, 222, 0, 0];
    let wide: &[u8] = &[65, 0, 0, 0, 144, 250, 1, 0, 0, 0, 0, 0];
    for (enc, expected) in [
        (NSUTF16StringEncoding, little),
        (NSUTF16LittleEndianStringEncoding, little),
        (
            NSUTF16BigEndianStringEncoding,
            &[0, 65, 216, 62, 222, 144, 0, 0],
        ),
        (NSUTF32StringEncoding, wide),
        (NSUTF32LittleEndianStringEncoding, wide),
        (
            NSUTF32BigEndianStringEncoding,
            &[0, 0, 0, 65, 0, 1, 250, 144, 0, 0, 0, 0],
        ),
    ] {
        let ptr: ConstPtr<u8> = msg![env; name cStringUsingEncoding:enc];
        assert_eq!(env.mem.bytes_at(ptr, expected.len() as u32), expected);
    }
    let ascii: ConstPtr<u8> = msg![env; name cStringUsingEncoding:NSASCIIStringEncoding];
    assert!(ascii.is_null());
    let simple = get_static_str(env, "Evan");
    for enc in [
        NSShiftJISStringEncoding,
        NSDOSKoreanStringEncoding,
        NSUTF8StringEncoding,
    ] {
        let ptr: ConstPtr<u8> = msg![env; simple cStringUsingEncoding:enc];
        assert_eq!(env.mem.bytes_at(ptr, 5), b"Evan\0");
    }
    release(env, pool);
}

#[test]
fn phase2_struct_pointer_signature_boundaries() {
    use crate::mem::ConstPtr;
    let env = &mut guest();
    let pool: id = msg_class![env;NSAutoreleasePool new];
    for pointer in [
        r#"^{Body=iS{Position={Vec=ff}{Vec=ff}}^{Body}^v}"#,
        r#"^^{Node="a}b"[2{Vec=ff}]^{Node}}"#,
        "^{Opaque}",
    ] {
        let encoding = format!("v16@0:4{pointer}8@12");
        let raw = env
            .mem
            .alloc_and_write_cstr(encoding.as_bytes())
            .cast_const();
        let sig: id = msg_class![env;NSMethodSignature signatureWithObjCTypes:raw];
        let n: u32 = msg![env;sig numberOfArguments];
        assert_eq!(n, 4);
        for (i, expected) in ["@", ":", pointer, "@"].iter().enumerate() {
            let arg: ConstPtr<u8> = msg![env;sig getArgumentTypeAtIndex:(i as u32)];
            assert_eq!(env.mem.cstr_at(arg), expected.as_bytes());
        }
        let inv: id = msg_class![env;NSInvocation invocationWithMethodSignature:sig];
        assert_ne!(inv, nil);
    }
    release(env, pool);
}

#[cfg(target_os = "windows")]
#[test]
fn phase26b_float_rectangles_match_integer_state_and_preserve_guards() {
    use crate::gles::gles11_raw::*;
    let mut env = guest();
    env.window = Some(Box::new(crate::window::Window::new(
        "Rectangle query test",
        None,
        None,
        &env.options,
    )));
    let mut g = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
    unsafe {
        g.Scissor(-13, 17, 83, 41);
        g.Viewport(11, -7, 91, 36);
        for (name, expected) in [(SCISSOR_BOX, [-13, 17, 83, 41]), (VIEWPORT, [11, -7, 91, 36])] {
            let mut out = [1234.0; 6];
            g.GetFloatv(name, out.as_mut_ptr().add(1));
            assert_eq!(g.GetError(), NO_ERROR);
            assert_eq!((out[0], out[5]), (1234.0, 1234.0));
            let mut ints = [0; 4];
            g.GetIntegerv(name, ints.as_mut_ptr());
            assert_eq!(ints, expected);
            assert_eq!(out[1..5], expected.map(|i| i as f32));
        }
    }
}

#[cfg(target_os = "windows")]
#[test]
fn phase3_point_vbo_renders_distinct_sizes_and_restores_state() {
    use crate::gles::gles11_raw::*;
    let mut env = guest();
    env.window = Some(Box::new(crate::window::Window::new(
        "Phase3 - particle sizes",
        None,
        None,
        &env.options,
    )));
    let mut g = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
    unsafe {
        let mut vao = 0;
        g.GenVertexArraysOES(1, &mut vao);
        assert_ne!(vao, 0);
        g.BindVertexArrayOES(vao);
        assert_eq!(g.IsVertexArrayOES(vao), TRUE);
        g.EnableClientState(VERTEX_ARRAY);
        g.EnableClientState(0x8b9c);
        g.BindVertexArrayOES(0);
        assert_eq!(g.IsEnabled(0x8b9c), FALSE);
        let mut enabled = TRUE;
        g.GetBooleanv(VERTEX_ARRAY, &mut enabled);
        assert_eq!(enabled, FALSE);
        g.BindVertexArrayOES(vao);
        g.GetBooleanv(VERTEX_ARRAY, &mut enabled);
        assert_eq!(enabled, TRUE);
        assert_eq!(g.IsEnabled(0x8b9c), TRUE);
        g.BindVertexArrayOES(0);
        g.DeleteVertexArraysOES(1, &vao);
        assert_eq!(g.IsVertexArrayOES(vao), FALSE);
        let mut vbo = 0;
        let data: [f32; 14] = [-0.5, 0., 2., 0., 0., 0., 0., 0.5, 0., 8., 0., 0., 0., 0.];
        g.Viewport(0, 0, 64, 32);
        g.ClearColor(0., 0., 0., 1.);
        g.Clear(COLOR_BUFFER_BIT);
        g.Color4f(1., 1., 1., 1.);
        g.GenBuffers(1, &mut vbo);
        g.BindBuffer(ARRAY_BUFFER, vbo);
        g.BufferData(ARRAY_BUFFER, 56, data.as_ptr().cast(), STATIC_DRAW);
        g.EnableClientState(VERTEX_ARRAY);
        g.VertexPointer(2, FLOAT, 28, std::ptr::null());
        g.PointSize(4.);
        g.EnableClientState(0x8b9c);
        g.PointSizePointerOES(FLOAT, 28, 8usize as _);
        g.BindBuffer(ARRAY_BUFFER, 0);
        g.DrawArrays(POINTS, 0, 2);
        let mut pixels = vec![0u8; 64 * 32 * 4];
        g.ReadPixels(
            0,
            0,
            64,
            32,
            RGBA,
            UNSIGNED_BYTE,
            pixels.as_mut_ptr().cast(),
        );
        let count = |bytes: &[u8], side: usize| {
            bytes
                .chunks_exact(4)
                .enumerate()
                .filter(|(i, p)| (i % 64) / 32 == side && p[0] > 150)
                .count()
        };
        assert_eq!((count(&pixels, 0), count(&pixels, 1)), (4, 64));
        let mut current = -1;
        g.GetIntegerv(ARRAY_BUFFER_BINDING, &mut current);
        assert_eq!(current, 0);
        let sizes = env.mem.alloc(8).cast::<i32>();
        env.mem.write(sizes, 6i32 << 16);
        env.mem.write(sizes + 1, 2i32 << 16);
        let indices = env.mem.alloc(2).cast::<u8>();
        env.mem.write(indices, 1u8);
        env.mem.write(indices + 1, 0u8);
        g.PointSizePointerOES(FIXED, 0, env.mem.ptr_at(sizes, 2).cast());
        g.GetIntegerv(0x898a, &mut current);
        assert_eq!(current as u32, FIXED);
        g.PointSizePointerOES(FLOAT, -1, std::ptr::null());
        assert_eq!(g.GetError(), INVALID_VALUE);
        g.Clear(COLOR_BUFFER_BIT);
        assert!(g.point_array_draw(
            &env.mem,
            0,
            2,
            Some((UNSIGNED_BYTE, env.mem.ptr_at(indices, 2) as usize))
        ));
        g.ReadPixels(
            0,
            0,
            64,
            32,
            RGBA,
            UNSIGNED_BYTE,
            pixels.as_mut_ptr().cast(),
        );
        assert_eq!((count(&pixels, 0), count(&pixels, 1)), (36, 4));
        g.DisableClientState(0x8b9c);
        env.mem.free(indices.cast());
        env.mem.free(sizes.cast());
        g.Clear(COLOR_BUFFER_BIT);
        g.DrawArrays(POINTS, 0, 2);
        g.ReadPixels(
            0,
            0,
            64,
            32,
            RGBA,
            UNSIGNED_BYTE,
            pixels.as_mut_ptr().cast(),
        );
        assert_eq!((count(&pixels, 0), count(&pixels, 1)), (16, 16));
        g.DisableClientState(VERTEX_ARRAY);
        g.DeleteBuffers(1, &vbo);
        assert_eq!(g.GetError(), NO_ERROR);
    }
}

#[test]
fn phase3_file_url_binary_writes() {
    let mut e = guest();
    let root = std::env::temp_dir().join(format!(
        "idared-phase3-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    *e.fs = crate::fs::Fs::new_fake_fs_with_writable_host_root(&root);
    let env = &mut e;
    let pool: id = msg_class![env;NSAutoreleasePool new];
    let path = get_static_str(env, "/snapshot.dat");
    let url: id = msg_class![env;NSURL fileURLWithPath:path];
    let remote = get_static_str(env, "https://example.invalid/snapshot.dat");
    let other: id = msg_class![env;NSURL URLWithString:remote];
    assert_ne!(other, nil);
    for (atomic, bytes) in [(false, &b"a\0bc"[..]), (true, &b"z\xff"[..])] {
        let ptr = env.mem.alloc_and_write_cstr(bytes);
        let raw: crate::mem::ConstVoidPtr = ptr.cast().cast_const();
        let n = bytes.len() as u32;
        let data: id = msg_class![env;NSData dataWithBytes:raw length:n];
        env.mem.free(ptr.cast());
        let success: bool = msg![env;data writeToURL:url atomically:atomic];
        assert!(success);
        let bad: bool = msg![env;data writeToURL:other atomically:atomic];
        assert!(!bad);
        assert_eq!(std::fs::read(root.join("snapshot.dat")).unwrap(), bytes);
    }
    release(env, pool);
    std::fs::remove_file(root.join("snapshot.dat")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "Live SDL window needs the macOS main thread. Covered by the Windows graphics suite."
)]
fn phase4_limited_npot_rgba4444_renders_non_square_sheet() {
    use crate::gles::gles11_raw::*;
    let mut env = guest();
    env.window = Some(Box::new(crate::window::Window::new(
        "Phase 4 - texture contract",
        None,
        None,
        &env.options,
    )));
    let mut g = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
    unsafe {
        let mut texture = 0;
        g.GenTextures(1, &mut texture);
        g.BindTexture(TEXTURE_2D, texture);
        for axis in [TEXTURE_WRAP_S, TEXTURE_WRAP_T] {
            g.TexParameteri(TEXTURE_2D, axis, CLAMP_TO_EDGE as _);
        }
        for filter in [TEXTURE_MIN_FILTER, TEXTURE_MAG_FILTER] {
            g.TexParameteri(TEXTURE_2D, filter, NEAREST as _);
        }
        g.Enable(TEXTURE_2D);
        let v = [-1f32, -1., 1., -1., -1., 1., 1., 1.];
        let t = [0f32, 0., 1., 0., 0., 1., 1., 1.];
        g.EnableClientState(VERTEX_ARRAY);
        g.EnableClientState(TEXTURE_COORD_ARRAY);
        g.VertexPointer(2, FLOAT, 0, v.as_ptr().cast());
        g.TexCoordPointer(2, FLOAT, 0, t.as_ptr().cast());
        g.Viewport(0, 0, 8, 8);
        g.PixelStorei(UNPACK_ALIGNMENT, 1);
        for (w, h) in [(512, 898), (61, 127)] {
            let pixels: Vec<u16> = (0..w * h)
                .map(|i| match (i % w < w / 2, i / w < h / 2) {
                    (true, true) => 0xf00f,
                    (true, false) => 0x0f0f,
                    (false, true) => 0x00ff,
                    _ => 0xffff,
                })
                .collect();
            g.TexImage2D(
                TEXTURE_2D,
                0,
                RGBA as _,
                w,
                h,
                0,
                RGBA,
                UNSIGNED_SHORT_4_4_4_4,
                pixels.as_ptr().cast(),
            );
            g.Clear(COLOR_BUFFER_BIT);
            g.DrawArrays(TRIANGLE_STRIP, 0, 4);
            let mut samples = [0u8; 256];
            g.ReadPixels(0, 0, 8, 8, RGBA, UNSIGNED_BYTE, samples.as_mut_ptr().cast());
            assert_eq!(g.GetError(), NO_ERROR);
            for (i, expected) in [
                (9, [255, 0, 0]),
                (14, [0, 0, 255]),
                (49, [0, 255, 0]),
                (54, [255, 255, 255]),
            ] {
                assert_eq!(&samples[i * 4..i * 4 + 3], &expected);
            }
        }
        g.PixelStorei(UNPACK_ALIGNMENT, 4);
        g.DisableClientState(VERTEX_ARRAY);
        g.DisableClientState(TEXTURE_COORD_ARRAY);
        g.DeleteTextures(1, &texture);
    }
}

#[test]
fn phase4_sprite_geometry_from_strings() {
    use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
    use crate::frameworks::uikit::ui_geometry::{
        CGPointFromString, CGRectFromString, CGSizeFromString,
    };
    let env = &mut guest();
    let expected = CGRect {
        origin: CGPoint { x: 1.0, y: 1.0 },
        size: CGSize {
            width: 153.0,
            height: 67.0,
        },
    };
    for text in [
        "{{1,1},{153,67}}",
        "{{1, 1}, {153, 67}}",
        " { {1 , 1} ,\t{153, 67} } ",
    ] {
        let s = get_static_str(env, text);
        assert_eq!(CGRectFromString(env, s), expected, "{text}");
    }
    let point = get_static_str(env, "{-4.5,2}");
    assert_eq!(CGPointFromString(env, point), CGPoint { x: -4.5, y: 2.0 });
    let size = get_static_str(env, "{153,67}");
    assert_eq!(CGSizeFromString(env, size), { expected.size });
    for bad in [
        "{{1,1}{153,67}}",
        "{{1,1},{153,67,8}}",
        "{{1,1},{153,67}",
        "{{1,1},{,67}}",
        "{{1,1},{153,67}}x",
    ] {
        let s = get_static_str(env, bad);
        assert_eq!(CGRectFromString(env, s), CGRect::default(), "{bad}");
    }
}

#[test]
fn phase5_capitalized_string_through_guest_dispatch() {
    use crate::frameworks::foundation::ns_string::to_rust_string;
    let env = &mut guest();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    for (source, expected) in [
        ("herobox", "Herobox"),
        ("", ""),
        ("  mIXed  CASE\t2nd-name_ABC", "  Mixed  Case\t2Nd-Name_Abc"),
        ("dON'T ÉCOLE straße", "Don't École Straße"),
        ("e\u{301}COLE", "E\u{301}cole"),
    ] {
        let s = get_static_str(env, source);
        let inner: id = msg_class![env; NSAutoreleasePool new];
        let result: id = msg![env; s capitalizedString];
        retain(env, result);
        release(env, inner);
        assert_eq!(to_rust_string(env, result), expected);
        assert_eq!(to_rust_string(env, s), source);
        release(env, result);
    }
    release(env, pool);
}

#[test]
fn phase5_absent_geometry_values_are_zero() {
    use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
    use crate::frameworks::uikit::ui_geometry::*;
    let env = &mut guest();
    assert_eq!(CGPointFromString(env, nil), CGPoint::default());
    assert_eq!(CGSizeFromString(env, nil), CGSize::default());
    assert_eq!(CGRectFromString(env, nil), CGRect::default());
}

#[test]
fn phase5_borderless_field_keeps_custom_background_visible() {
    use crate::frameworks::uikit::ui_color::get_rgba;
    let env = &mut guest();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let field: id = msg_class![env; UITextField new];
    let children: id = msg![env; field subviews];
    let label: id = msg![env; children objectAtIndex:0u32];
    let color: id = msg![env; label backgroundColor];
    assert_eq!(get_rgba(&env.objc, color).3, 0.0);
    let field_color: id = msg![env; field backgroundColor];
    assert_eq!(get_rgba(&env.objc, field_color).3, 0.0);
    let black: id = msg_class![env; UIColor blackColor];
    () = msg![env; field setBackgroundColor:black];
    let field_color: id = msg![env; field backgroundColor];
    assert_eq!(get_rgba(&env.objc, field_color), (0., 0., 0., 1.));
    let color: id = msg![env; label backgroundColor];
    assert_eq!(get_rgba(&env.objc, color).3, 0.0);
    release(env, field);
    release(env, pool);
}

#[test]
fn phase5_immutable_factory_shares_only_static_strings() {
    use crate::frameworks::foundation::ns_string::to_rust_string;
    let env = &mut guest();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let literal = get_static_str(env, "Frost");
    let second = get_static_str(env, "Fire");
    let inner: id = msg_class![env; NSAutoreleasePool new];
    let shared: id = msg_class![env; NSString stringWithString:literal];
    assert_eq!(shared, literal);
    let mutable: id = msg_class![env; NSMutableString stringWithString:literal];
    assert_ne!(mutable, literal);
    let snapshot: id = msg_class![env; NSString stringWithString:mutable];
    assert_ne!(snapshot, mutable);
    () = msg![env; mutable setString:second];
    assert_eq!(to_rust_string(env, mutable), "Fire");
    assert_eq!(to_rust_string(env, snapshot), "Frost");
    let dynamic: id = msg_class![env; NSString stringWithString:snapshot];
    assert_ne!(dynamic, snapshot);
    retain(env, dynamic);
    release(env, inner);
    assert_eq!(to_rust_string(env, shared), "Frost");
    assert_eq!(to_rust_string(env, dynamic), "Frost");
    release(env, dynamic);
    release(env, pool);
}

#[test]
fn phase6_empty_label_draw_without_pixels_preserves_measurement() {
    use crate::frameworks::core_graphics::{CGRect, CGSize};
    let env = &mut guest();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let font: id = msg_class![env; UIFont systemFontOfSize:16.0_f32];
    let label = get_static_str(env, "");
    let rect = CGRect::default();
    let measured: CGSize = msg![env; label sizeWithFont:font constrainedToSize:(rect.size)];
    let drawn: CGSize = msg![env; label drawInRect:rect withFont:font];
    assert_eq!(drawn, measured);
    release(env, pool);
}

#[test]
fn phase7_class_membership_uses_metaclass_but_subclassing_uses_class() {
    use crate::objc::ObjC;
    let env = &mut guest();
    let parent = env.objc.get_known_class("UIView", &mut env.mem);
    let child = env.objc.get_known_class("UILabel", &mut env.mem);
    let meta = ObjC::read_isa(child, &env.mem);
    let parent_meta = ObjC::read_isa(parent, &env.mem);
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let label: id = msg![env; child new];
    for (receiver, class, expected_kind, expected_member) in [
        (child, parent, false, false),
        (child, child, false, false),
        (child, meta, true, true),
        (child, parent_meta, true, false),
        (label, child, true, true),
        (label, parent, true, false),
        (label, meta, false, false),
    ] {
        let kind: bool = msg![env; receiver isKindOfClass:class];
        let member: bool = msg![env; receiver isMemberOfClass:class];
        assert_eq!((kind, member), (expected_kind, expected_member));
    }
    let subclass: bool = msg![env; child isSubclassOfClass:parent];
    assert!(subclass);
    release(env, label);
    release(env, pool);
}

#[test]
fn phase8_coders_report_keyed_support_and_round_trip_a_named_value() {
    let env = &mut guest();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let base: id = msg_class![env; NSCoder new];
    let writer: id = msg_class![env; NSKeyedArchiver new];
    let key = get_static_str(env, "testKey");
    let value = get_static_str(env, "saved");
    () = msg![env; writer encodeObject:value forKey:key];
    let data: id = msg![env; writer encodedData];
    let reader: id = msg_class![env; NSKeyedUnarchiver alloc];
    let reader: id = msg![env; reader initForReadingWithData:data];
    let read: id = msg![env; reader decodeObjectForKey:key];
    let equal: bool = msg![env; read isEqual:value];
    assert!(equal);
    for (coder, expected) in [(base, false), (writer, true), (reader, true)] {
        let keyed: bool = msg![env; coder allowsKeyedCoding];
        assert_eq!(keyed, expected);
        release(env, coder);
    }
    release(env, pool);
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "Live SDL window needs the macOS main thread. Covered by the Windows graphics suite."
)]
fn phase28_signed_byte_vertex_triangle() {
    use crate::gles::gles11_raw::*;
    let mut env = guest();
    env.window = Some(Box::new(crate::window::Window::new(
        "Signed byte vertices",
        None,
        None,
        &env.options,
    )));
    let mut g = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
    unsafe {
        let mut vbo = 0;
        let data: [i8; 9] = [-1, -1, 127, 1, -1, 127, 0, 1, 127];
        g.Viewport(0, 0, 32, 32);
        g.ClearColor(0., 0., 0., 1.);
        g.Color4f(1., 1., 1., 1.);
        g.GenBuffers(1, &mut vbo);
        g.BindBuffer(ARRAY_BUFFER, vbo);
        g.BufferData(ARRAY_BUFFER, 9, data.as_ptr().cast(), STATIC_DRAW);
        g.EnableClientState(VERTEX_ARRAY);
        g.VertexPointer(2, BYTE, 3, std::ptr::null());
        g.BindBuffer(ARRAY_BUFFER, 0);
        let ids = env.mem.alloc(3);
        env.mem.bytes_at_mut(ids.cast(), 3).copy_from_slice(&[2,0,1]);
        for indices in [None, Some((UNSIGNED_BYTE, env.mem.ptr_at(ids.cast::<u8>(), 3) as usize))] {
            g.Clear(COLOR_BUFFER_BIT);
            assert!(g.byte_vertex_draw(&env.mem, TRIANGLES, 0, 3, indices));
            let mut pixels = vec![0u8; 32 * 32 * 4];
            g.ReadPixels(0, 0, 32, 32, RGBA, UNSIGNED_BYTE, pixels.as_mut_ptr().cast());
            assert!(pixels[4 * (32 * 13 + 11)] > 240);
            assert!(pixels[4 * (32 * 28 + 3)] < 10);
            let mut val = 0;
            for (key, expected) in [(VERTEX_ARRAY_TYPE, BYTE), (VERTEX_ARRAY_STRIDE, 3),
                (VERTEX_ARRAY_BUFFER_BINDING, vbo), (ARRAY_BUFFER_BINDING, 0)] {
                g.GetIntegerv(key, &mut val);
                assert_eq!(val as u32, expected);
            }
            assert_eq!(g.GetError(), NO_ERROR);
        }
        env.mem.free(ids);
        g.DeleteBuffers(1, &vbo);
    }
}
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "Live SDL window needs the macOS main thread. Covered by the Windows graphics suite."
)]
fn phase28_palette_triangle_from_buffer_and_guest_indices() {
    use crate::gles::gles11_raw::*;
    let mut env = guest();
    env.window = Some(Box::new(crate::window::Window::new(
        "Matrix palette probe",
        None,
        None,
        &env.options,
    )));
    let mut g = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
    unsafe {
        let mut vbo = 0;
        // Two influences with equal weights, slot 1 moves two units right.
        let mut data = Vec::new();
        for x in [[-1f32, -0.5], [-0.25, -0.5], [-0.625, 0.5]] {
            for v in [x[0], x[1], 0.5, 0.5] {
                data.extend(v.to_le_bytes());
            }
            data.extend([0u8, 1, 0, 0]);
        }
        g.Viewport(0, 0, 32, 32);
        g.ClearColor(0., 0., 0., 1.);
        g.Color4f(1., 1., 1., 1.);
        g.GenBuffers(1, &mut vbo);
        g.BindBuffer(ARRAY_BUFFER, vbo);
        g.BufferData(
            ARRAY_BUFFER,
            data.len() as _,
            data.as_ptr().cast(),
            STATIC_DRAW,
        );
        g.EnableClientState(VERTEX_ARRAY);
        g.VertexPointer(2, FLOAT, 20, std::ptr::null());
        g.MatrixIndexPointerOES(2, UNSIGNED_BYTE, 20, 16 as _);
        g.WeightPointerOES(2, FLOAT, 20, 8 as _);
        g.BindBuffer(ARRAY_BUFFER, 0);
        g.EnableClientState(0x8844);
        g.EnableClientState(0x86ad);
        g.Enable(0x8840);
        g.Translatef(0., 1., 0.);
        g.CurrentPaletteMatrixOES(1);
        g.LoadPaletteFromModelViewMatrixOES();
        g.MatrixMode(0x8840);
        g.LoadIdentity();
        g.Translatef(2., 0., 0.);
        g.MatrixMode(MODELVIEW);
        g.Translatef(-0.125, -1., 0.);
        let ptr = env.mem.alloc(3);
        env.mem
            .bytes_at_mut(ptr.cast(), 3)
            .copy_from_slice(&[0, 1, 2]);
        for ids in [
            None,
            Some((UNSIGNED_BYTE, env.mem.ptr_at(ptr.cast::<u8>(), 3) as usize)),
        ] {
            g.Clear(COLOR_BUFFER_BIT);
            assert!(g.palette_draw(&env.mem, TRIANGLES, 0, 3, ids));
            let mut px = vec![0u8; 4096];
            g.ReadPixels(0, 0, 32, 32, RGBA, UNSIGNED_BYTE, px.as_mut_ptr().cast());
            assert!(px[4 * (32 * 13 + 22)] > 240);
            assert!(px[4 * (32 * 13 + 6)] < 10);
            let mut m = [0f32; 16];
            g.GetFloatv(MODELVIEW_MATRIX, m.as_mut_ptr());
            assert_eq!(m[12], -0.125);
            assert_eq!(m[13], 0.);
            for (key, value) in [
                (0x8843, 1),
                (0x8846, 2),
                (0x8b9e, vbo),
                (0x889e, vbo),
                (VERTEX_ARRAY_STRIDE, 20),
                (VERTEX_ARRAY_BUFFER_BINDING, vbo),
                (ARRAY_BUFFER_BINDING, 0),
            ] {
                let mut a = 0;
                g.GetIntegerv(key, &mut a);
                assert_eq!(a as u32, value);
            }
            assert_eq!(g.GetError(), NO_ERROR);
        }
        g.Disable(0x8840);
        assert!(!g.palette_draw(&env.mem, TRIANGLES, 0, 3, None));
        g.CurrentPaletteMatrixOES(99);
        assert_eq!(g.GetError(), INVALID_VALUE);
        env.mem.free(ptr);
        g.DeleteBuffers(1, &vbo);
    }
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "Live SDL window needs the macOS main thread. Covered by the Windows graphics suite."
)]
fn phase28_oes_read_format_matches_actual_readback() {
    use crate::gles::gles11_raw::*;
    let mut env = guest();
    env.window = Some(Box::new(crate::window::Window::new(
        "Preferred read format",
        None,
        None,
        &env.options,
    )));
    let mut g = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
    unsafe {
        let mut format = 0;
        let mut kind = 0;
        g.ClearColor(1., 0.5, 0., 1.);
        g.Clear(COLOR_BUFFER_BIT);
        g.GetIntegerv(0x8b9b, &mut format);
        g.GetIntegerv(0x8b9a, &mut kind);
        assert_eq!((format as u32, kind as u32), (RGBA, UNSIGNED_BYTE));
        let mut pixels = [0u8; 8];
        g.ReadPixels(0, 0, 2, 1, format as _, kind as _, pixels.as_mut_ptr().cast());
        assert_eq!(g.GetError(), NO_ERROR);
        for pixel in pixels.chunks_exact(4) {
            assert_eq!((pixel[0], pixel[2], pixel[3]), (255, 0, 255));
            assert!((126..=130).contains(&pixel[1]));
        }
    }
}
