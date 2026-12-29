//! Focused guest-ABI reproductions for the Dev 2.24 Foundation/bitmap batch.
use crate::abi::{CallFromHost, GuestFunction};
use crate::frameworks::core_foundation::time::CFGregorianDate;
use crate::frameworks::foundation::ns_string::from_rust_string;
use crate::mem::{ConstPtr, MutVoidPtr};
use crate::objc::{id, msg, msg_class, nil, release, retain, SEL};
use crate::Environment;

fn api(env: &mut Environment, name: &str) -> GuestFunction {
    let &(symbol, function) = crate::dyld::DYLIB_LIST.iter()
        .flat_map(|lib| lib.function_exports.iter().flat_map(|list| list.iter()))
        .find(|(symbol, _)| *symbol == name).unwrap();
    env.dyld.create_guest_function(&mut env.mem, symbol, function)
}

// A real guest call can yield at each SVC. Supply a stack and a bounded
// cooperative executor, instead of using the host-only fake fixture directly.
fn with_guest_test(test: impl FnOnce(&mut Environment) + 'static) {
    use corosensei::{Coroutine, CoroutineResult};
    let mut env = Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    env.threads[0].stack = Some(stack.to_bits()..=stack.to_bits() + 0xffff);
    let mut coroutine = Coroutine::new(move |yielder, mut env: Environment| {
        env.with_yielder(yielder, move |env| {
            let pool: id = msg_class![env; NSAutoreleasePool new];
            test(env);
            release(env, pool);
        });
        env
    });
    for _ in 0..10_000 {
        match coroutine.resume(env) {
            CoroutineResult::Return(_) => return,
            CoroutineResult::Yield(next) => {
                assert!(matches!(next.threads[0].blocked_by,
                    crate::environment::ThreadBlock::NotBlocked));
                env = next;
            }
        }
    }
    panic!("guest ABI fixture exceeded its yield budget");
}

#[test]
fn phase12_offline_player_completes_copied_request_once() {
    use crate::frameworks::foundation::NSInteger;
    use crate::libc::dispatch::BlockLiteral;
    with_guest_test(|env| {
        let player: id = msg_class![env; GKLocalPlayer localPlayer];
        let again: id = msg_class![env; GKLocalPlayer localPlayer];
        assert_ne!(player, nil);
        assert_eq!(player, again);
        let signed_in: bool = msg![env; player isAuthenticated];
        assert!(!signed_in);
        let out = env.mem.alloc_and_write(nil);
        let code = env.mem.alloc(12).cast::<u32>();
        // Read the captured destination from the copied block, store NSError.
        for (i,word) in [0xe5902014u32,0xe5821000,0xe12fff1e].into_iter().enumerate() {
            env.mem.write(code+i as u32,word);
        }
        let desc = env.mem.alloc(8).cast::<u32>();
        env.mem.write(desc+1,24u32);
        let block = env.mem.alloc(24).cast::<u32>();
        for (i,v) in [0,0,0,code.to_bits(),desc.to_bits(),out.to_bits()].into_iter().enumerate() {
            env.mem.write(block+i as u32,v);
        }
        let handler = block.cast::<BlockLiteral>();
        () = msg![env; player authenticateWithCompletionHandler:handler];
        assert_eq!(env.mem.read(out),nil);
        env.mem.write(block+5,0u32);
        crate::frameworks::game_kit::complete_pending(env);
        let error: id = env.mem.read(out);
        let status: NSInteger = msg![env; error code];
        let domain: id = msg![env; error domain];
        assert_eq!(status,6);
        assert_eq!(crate::frameworks::foundation::ns_string::to_rust_string(env,domain),"GKErrorDomain");
        env.mem.write(out,nil);
        crate::frameworks::game_kit::complete_pending(env);
        assert_eq!(env.mem.read(out),nil);
        let signed_in: bool = msg![env; player isAuthenticated];
        assert!(!signed_in);
    });
}

#[test]
fn phase6_url_get_string_borrows_spelling_across_autorelease() {
    use crate::frameworks::foundation::ns_string::to_rust_string;
    with_guest_test(|env| {
        let get = api(env, "_CFURLGetString");
        for (source, file, expected) in [
            ("https://example.invalid/a%20b?c#d", false, "https://example.invalid/a%20b?c#d"),
            ("file:///A%20B", false, "file:///A%20B"),
            ("/A B/%#?é", true, "file:///A%20B/%25%23%3F%C3%A9/"),
            ("../sprite.png", false, "../sprite.png"),
        ] {
            let pool: id = msg_class![env; NSAutoreleasePool new];
            let arg = from_rust_string(env, source.to_owned());
            let url: id = msg_class![env; NSURL alloc];
            let url: id = if file {
                msg![env; url initFileURLWithPath:arg isDirectory:true]
            } else {
                let root = from_rust_string(env, "https://example.invalid/maps/".to_owned());
                let base: id = msg_class![env; NSURL URLWithString:root];
                release(env, root);
                msg![env; url initWithString:arg relativeToURL:base]
            };
            release(env, arg);
            let spelling: id = get.call_from_host(env, (url,));
            release(env, pool);
            assert_eq!(to_rust_string(env, spelling), expected);
            let again: id = get.call_from_host(env, (url,));
            assert_eq!(again, spelling);
            assert_eq!(env.objc.get_refcount(again).get(), 1);
            release(env, url);
            assert_eq!(env.objc.refcount_for_diagnostics(again), None);
        }
    });
}

#[test]
fn cocos_contract_signed_dates_use_guest_struct_return() {
    with_guest_test(|env| {
        let f = api(env, "_CFAbsoluteTimeGetGregorianDate");
        for (time, year, month, day, hours, minutes, seconds) in [
            (-3_061_152_000.0, 1904, 1, 1, 0, 0, 0.0),
            (-978_307_200.0, 1970, 1, 1, 0, 0, 0.0),
            (-0.25, 2000, 12, 31, 23, 59, 59.75),
            (0.0, 2001, 1, 1, 0, 0, 0.0),
            (1_262_304_000.5, 2041, 1, 1, 0, 0, 0.5),
        ] {
            let out = env.mem.alloc(16).cast::<CFGregorianDate>();
            // Darwin ARM returns this struct through an explicit r0 pointer.
            let _: () = f.call_from_host(env, (out, time, nil));
            let actual = env.mem.read(out);
            env.mem.free(out.cast());
            assert_eq!(actual, CFGregorianDate { year, month, day, hours, minutes, seconds });
        }
    });
}

#[test]
fn cocos_contract_unsigned_byte_boxing_round_trips() {
    with_guest_test(|env| {
        for value in [0u8, 127, 128, 255] {
            let number: id = msg_class![env; NSNumber numberWithUnsignedChar:value];
            let byte: u8 = msg![env; number unsignedCharValue];
            let wide: u32 = msg![env; number unsignedIntValue];
            assert_eq!((byte, wide), (value, u32::from(value)));
            let data: id = msg_class![env; NSKeyedArchiver archivedDataWithRootObject:number];
            let decoded: id = msg_class![env; NSKeyedUnarchiver unarchiveObjectWithData:data];
            let wide: u32 = msg![env; decoded unsignedIntValue];
            assert_eq!(wide, u32::from(value));
        }
    });
}

#[test]
fn cocos_contract_kvc_keeps_object_identity_for_guest_setter() {
    with_guest_test(|env| {
        let class: id = msg_class![env; NSObject class];
        let select = api(env, "_sel_registerName");
        let name = env.mem.alloc_and_write_cstr(b"setPayload:").cast_const();
        let selector: SEL = select.call_from_host(env, (name,));
        let output = env.mem.alloc_and_write(nil);
        let code = env.mem.alloc(16).cast::<u32>();
        // ARM setter: store its third argument verbatim, with no boxing or
        // retain.
        for (i, word) in [0xe59f_3004u32, 0xe583_2000, 0xe12f_ff1e, output.to_bits()].into_iter().enumerate() {
            env.mem.write(code + i as u32, word);
        }
        let implementation = GuestFunction::from_addr_with_thumb_bit(code.to_bits());
        let types: ConstPtr<u8> = env.mem.alloc_and_write_cstr(b"v12@0:4@8").cast_const();
        let add = api(env, "_class_addMethod");
        let added: bool = add.call_from_host(env, (class, selector, implementation, types));
        assert!(added);
        let object: id = msg![env; class new];
        let key = from_rust_string(env, "payload".into());
        let number: id = msg_class![env; NSNumber numberWithInt:255];
        let value: id = msg_class![env; NSValue valueWithCGPoint:(crate::frameworks::core_graphics::CGPoint { x: 1.0, y: 2.0 })];
        for input in [number, value, nil] {
            () = msg![env; object setValue:input forKey:key];
            assert_eq!(env.mem.read(output), input);
        }
        for (method, encoding, property, expected) in [
            ("setSigned:", "v12@0:4i8", "signed", -17i32 as u32),
            ("setUnsigned:", "v12@0:4I8", "unsigned", 255u32),
        ] {
            let name = env.mem.alloc_and_write_cstr(method.as_bytes()).cast_const();
            let selector: SEL = select.call_from_host(env, (name,));
            let types = env.mem.alloc_and_write_cstr(encoding.as_bytes()).cast_const();
            let added: bool = add.call_from_host(env, (class, selector, implementation, types));
            assert!(added);
            let number: id = msg_class![env; NSNumber numberWithInt:(expected as i32)];
            let key = from_rust_string(env, property.into());
            () = msg![env; object setValue:number forKey:key];
            assert_eq!(env.mem.read(output).to_bits(), expected);
            release(env, key);
        }
        release(env, key);
        release(env, object);
    });
}

#[test]
fn cocos_contract_primitive_archive_booleans_reuse_uids_and_survive_teardown() {
    with_guest_test(|env| {
        use plist::{Dictionary, Uid, Value};
        let mut objects = Dictionary::new();
        objects.insert("$version".into(), Value::Integer(100000.into()));
        objects.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
        objects.insert("$objects".into(), Value::Array(vec![Value::String("$null".into()), Value::Boolean(true), Value::Boolean(false)]));
        let mut top = Dictionary::new();
        top.insert("yes".into(), Value::Uid(Uid::new(1)));
        top.insert("again".into(), Value::Uid(Uid::new(1)));
        top.insert("no".into(), Value::Uid(Uid::new(2)));
        objects.insert("$top".into(), Value::Dictionary(top));
        let mut bytes = Vec::new();
        Value::Dictionary(objects).to_writer_binary(&mut bytes).unwrap();
        let buffer: MutVoidPtr = env.mem.alloc(bytes.len() as u32);
        env.mem.bytes_at_mut(buffer.cast(), bytes.len() as u32).copy_from_slice(&bytes);
        let data: id = msg_class![env; NSData dataWithBytes:(buffer.cast_const()) length:(bytes.len() as u32)];
        let decoder: id = msg_class![env; NSKeyedUnarchiver alloc];
        let decoder: id = msg![env; decoder initForReadingWithData:data];
        let mut results = Vec::new();
        for name in ["yes", "again", "no"] {
            let key = from_rust_string(env, name.into());
            let value: id = msg![env; decoder decodeObjectForKey:key];
            results.push(value);
            retain(env, value);
            release(env, key);
        }
        assert_eq!(results[0], results[1]);
        release(env, decoder);
        let yes: bool = msg![env; (results[0]) boolValue];
        let no: bool = msg![env; (results[2]) boolValue];
        assert!(yes);
        assert!(!no);
        for value in results { release(env, value); }
        env.mem.free(buffer);
    });
}

#[test]
fn cocos_contract_alpha_bitmap_null_space_padding_and_image() {
    with_guest_test(|env| {
        use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
        let data = env.mem.alloc(8);
        env.mem.bytes_at_mut(data.cast(), 8).copy_from_slice(&[0, 0, 238, 238, 0, 0, 238, 238]);
        let create = api(env, "_CGBitmapContextCreate");
        let context: id = create.call_from_host(env, (data, 2u32, 2u32, 8u32, 4u32, nil, 7u32));
        let fill_color = api(env, "_CGContextSetRGBFillColor");
        let _: () = fill_color.call_from_host(env, (context, 1.0f32, 0.0f32, 0.0f32, 0.5f32));
        let rect = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 2.0, height: 2.0 } };
        let fill = api(env, "_CGContextFillRect");
        let _: () = fill.call_from_host(env, (context, rect));
        let bytes = env.mem.bytes_at(data.cast(), 8);
        assert!(bytes[0] == 127 || bytes[0] == 128);
        assert_eq!(bytes[0], bytes[1]);
        assert_eq!(&bytes[0..4], &bytes[4..8]);
        assert_eq!(&bytes[2..4], &[238, 238]);
        let make_image = api(env, "_CGBitmapContextCreateImage");
        let image: id = make_image.call_from_host(env, (context,));
        assert_ne!(image, nil);
        release(env, image);
        let clear = api(env, "_CGContextClearRect");
        let _: () = clear.call_from_host(env, (context, rect));
        assert_eq!(env.mem.bytes_at(data.cast(), 8), &[0, 0, 238, 238, 0, 0, 238, 238]);
        release(env, context);
        // Caller-owned storage remains valid after the context is destroyed.
        assert_eq!(env.mem.read(data.cast::<u8>()), 0);
        env.mem.free(data);
    });
}

#[test]
fn cocos_contract_offline_stream_callback_abi_and_lifetime() {
    with_guest_test(|env| {
        use crate::frameworks::core_foundation::cf_socket_stream::StreamError;
        let host = from_rust_string(env, "analytics.example".into());
        let read = env.mem.alloc_and_write(nil);
        let write = env.mem.alloc_and_write(nil);
        let create = api(env, "_CFStreamCreatePairWithSocketToHost");
        let _: () = create.call_from_host(env, (nil, host, 80u32, read, write));
        let stream = env.mem.read(read);
        let output = env.mem.alloc(20).cast::<u32>();
        for i in 0..5 { env.mem.write(output + i, 0u32); }
        // callback(stream,event,info): increment count; save stream and event.
        let words = [0xe592_3000u32, 0xe283_3001, 0xe582_3000, 0xe582_0004, 0xe582_1008, 0xe12f_ff1e];
        let code = env.mem.alloc(24).cast::<u32>();
        for (i, word) in words.into_iter().enumerate() { env.mem.write(code + i as u32, word); }
        // Context retain/release callbacks update distinct counters; retain
        // returns
        // info.
        let retain_code = env.mem.alloc(16).cast::<u32>();
        let release_code = env.mem.alloc(16).cast::<u32>();
        for (address, offset) in [(retain_code, 12u32), (release_code, 16u32)] {
            for (i, word) in [0xe590_1000 | offset, 0xe281_1001, 0xe580_1000 | offset, 0xe12f_ff1e].into_iter().enumerate() {
                env.mem.write(address + i as u32, word);
            }
        }
        let context = env.mem.alloc(20).cast::<u32>();
        for (i, word) in [0, output.to_bits(), retain_code.to_bits(), release_code.to_bits(), 0].into_iter().enumerate() {
            env.mem.write(context + i as u32, word);
        }
        let client = api(env, "_CFReadStreamSetClient");
        let ok: bool = client.call_from_host(env, (stream, 8u32, GuestFunction::from_addr_with_thumb_bit(code.to_bits()), context.cast::<std::ffi::c_void>()));
        assert!(ok);
        assert_eq!(env.mem.read(output + 3), 1);
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let mode = from_rust_string(env, "kCFRunLoopDefaultMode".into());
        let schedule = api(env, "_CFReadStreamScheduleWithRunLoop");
        let _: () = schedule.call_from_host(env, (stream, run_loop, mode));
        let open = api(env, "_CFReadStreamOpen");
        let opened: bool = open.call_from_host(env, (stream,));
        assert!(!opened);
        assert_eq!(env.mem.read(output), 0, "no synchronous callback from open");
        let get_error = api(env, "_CFReadStreamGetError");
        let out = env.mem.alloc(8).cast::<StreamError>();
        let _: () = get_error.call_from_host(env, (out, stream));
        let error = env.mem.read(out);
        env.mem.free(out.cast());
        let (domain, code) = (error.domain, error.error);
        assert_eq!((domain, code), (1, crate::libc::errno::ENETUNREACH));
        // Invoke the queued selector directly: the fake environment has no
        // window.
        () = msg![env; stream _deliverOfflineError:run_loop];
        () = msg![env; stream _deliverOfflineError:run_loop];
        assert_eq!(env.mem.read(output), 1, "one failure per stream");
        assert_eq!(env.mem.read(output + 1), stream.to_bits());
        assert_eq!(env.mem.read(output + 2), 8);
        assert_eq!(env.mem.read(output + 3), 2);
        assert_eq!(env.mem.read(output + 4), 1);
        let close = api(env, "_CFReadStreamClose");
        let _: () = close.call_from_host(env, (stream,));
        let ok: bool = client.call_from_host(env, (stream, 0u32, GuestFunction::from_addr_with_thumb_bit(0), MutVoidPtr::null()));
        assert!(ok);
        assert_eq!(env.mem.read(output + 4), 2);
        () = msg![env; run_loop cancelPerformSelectorsWithTarget:stream];
        release(env, stream);
        let write = env.mem.read(write);
        release(env, write);
        release(env, mode);
        release(env, host);
    });
}

#[test]
fn cocos_contract_iad_configuration_never_reports_loaded() {
    with_guest_test(|env| {
        use crate::frameworks::core_graphics::CGSize;
        let banner: id = msg_class![env; ADBannerView new];
        let identifier = from_rust_string(env, "ADBannerContentSizeIdentifier480x32".into());
        let size: CGSize = msg_class![env; ADBannerView sizeFromBannerContentSizeIdentifier:identifier];
        assert_eq!((size.width, size.height), (480.0, 32.0));
        () = msg![env; banner setCurrentContentSizeIdentifier:identifier];
        release(env, identifier);
        let current: id = msg![env; banner currentContentSizeIdentifier];
        assert_eq!(crate::frameworks::foundation::ns_string::to_rust_string(env, current), "ADBannerContentSizeIdentifier480x32");
        let loaded: bool = msg![env; banner isBannerLoaded];
        let action: bool = msg![env; banner isBannerViewActionInProgress];
        assert!(!loaded && !action);
        () = msg![env; banner cancelBannerViewAction];
        let delegate: id = msg_class![env; NSObject new];
        let class: id = msg![env; delegate class];
        let output = env.mem.alloc(8).cast::<u32>();
        env.mem.write(output, 0u32);
        env.mem.write(output + 1, 0u32);
        let code = env.mem.alloc(20).cast::<u32>();
        for (i, word) in [0xe59f_c008u32, 0xe58c_2000, 0xe58c_3004, 0xe12f_ff1e, output.to_bits()].into_iter().enumerate() {
            env.mem.write(code + i as u32, word);
        }
        let selector = env.objc.register_host_selector("bannerView:didFailToReceiveAdWithError:".into(), &mut env.mem);
        let types = env.mem.alloc_and_write_cstr(b"v16@0:4@8@12").cast_const();
        let add = api(env, "_class_addMethod");
        let added: bool = add.call_from_host(env, (class, selector, GuestFunction::from_addr_with_thumb_bit(code.to_bits()), types));
        assert!(added);
        () = msg![env; banner setDelegate:delegate];
        assert_eq!(env.mem.read(output), 0, "delegate must not run inline from setter");
        () = msg![env; banner _deliverUnavailableAd:nil];
        assert_eq!(env.mem.read(output), banner.to_bits());
        let error: id = crate::mem::Ptr::from_bits(env.mem.read(output + 1));
        let code: i32 = msg![env; error code];
        assert_eq!(code, 1);
        let domain: id = msg![env; error domain];
        assert_eq!(crate::frameworks::foundation::ns_string::to_rust_string(env, domain), "ADErrorDomain");
        let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
        () = msg![env; run_loop cancelPerformSelectorsWithTarget:banner];
        () = msg![env; banner setDelegate:nil];
        release(env, delegate);
        release(env, banner);
    });
}

#[test]
fn phase9_standardize_rect_guest_return_preserves_edges() {
    use crate::frameworks::core_graphics::{cg_geometry::CGRectNull, CGPoint, CGRect, CGSize};
    let rect = |x, y, width, height| CGRect {
        origin: CGPoint { x, y },
        size: CGSize { width, height },
    };
    with_guest_test(move |env| {
        let normalize = api(env, "_CGRectStandardize");
        for (source, expected) in [
            (rect(9.5, -4.0, -2.25, -3.0), rect(7.25, -7.0, 2.25, 3.0)),
            (rect(-1.0, 0.0, -3.0, 5.0), rect(-4.0, 0.0, 3.0, 5.0)),
            (rect(2.0, 3.0, 0.0, -4.0), rect(2.0, -1.0, 0.0, 4.0)),
            (CGRectNull, CGRectNull),
        ] {
            // GuestFunction's host caller requires an explicit hidden r0
            // result pointer. The rectangle's fourth word spills to the stack.
            let out = env.mem.alloc_and_write(CGRect::default());
            let _: () = normalize.call_from_host(env, (out, source));
            let result = env.mem.read(out);
            assert_eq!(result, expected);
            env.mem.write(out, CGRect::default());
            let _: () = normalize.call_from_host(env, (out, result));
            assert_eq!(env.mem.read(out), result);
            env.mem.free(out.cast());
        }
    });
}

#[test]
fn phase23_archive_sets() {
    with_guest_test(|env| {
        let a: id = msg_class![env; NSNumber numberWithInt:23i32];
        let b: id = msg_class![env; NSNumber numberWithInt:42i32];
        let source: id = msg_class![env; NSMutableSet new];
        for elem in [a, a, b] {
            () = msg![env; source addObject:elem];
        }
        let immutable: id = msg![env; source copy];
        for x in [source, immutable] {
            let data: id = msg_class![env; NSKeyedArchiver archivedDataWithRootObject:x];
            let y: id = msg_class![env; NSKeyedUnarchiver unarchiveObjectWithData:data];
            let count: u32 = msg![env; y count];
            assert_eq!(count, 2);
            for elem in [a, b] {
                let has: bool = msg![env; y containsObject:elem];
                assert!(has);
            }
            let mutable_class: id = msg_class![env; NSMutableSet class];
            let mutable: bool = msg![env; y isKindOfClass:mutable_class];
            assert_eq!(mutable, x == source);
            if mutable {
                () = msg![env; y removeObject:a];
                let count: u32 = msg![env; y count];
                assert_eq!(count, 1);
            }
        }
        release(env, immutable);
        release(env, source);
    });
}

#[test]
fn phase24_subtraction_uses_equality_and_survives_alias() {
    with_guest_test(|env| {
        let a: id = msg_class![env; NSNumber numberWithInt:1000i32];
        let b: id = msg_class![env; NSNumber numberWithInt:1000i32];
        assert_ne!(a, b);
        let other: id = msg_class![env; NSSet setWithObject:b];
        let set: id = msg_class![env; NSMutableSet new];
        let survivor: id = msg_class![env; NSObject new];
        () = msg![env; set addObject:a];
        () = msg![env; set addObject:survivor];
        () = msg![env; set minusSet:other];
        () = msg![env; set minusSet:other];
        let only: id = msg![env; set anyObject];
        assert_eq!(only, survivor);
        let count: u32 = msg![env; other count];
        assert_eq!(count, 1);
        () = msg![env; set minusSet:set];
        let count: u32 = msg![env; set count];
        assert_eq!(count, 0);
        release(env, set);
        release(env, survivor);
    });
}

#[test]
fn phase24_zoom_limits_and_default() {
    with_guest_test(|env| {
        let view: id = msg_class![env; UIScrollView new];
        let scale: f32 = msg![env; view zoomScale];
        assert_eq!(scale, 1.0);
        () = msg![env; view setMinimumZoomScale:0.5f32];
        () = msg![env; view setMaximumZoomScale:2.0f32];
        let low: f32 = msg![env; view minimumZoomScale];
        let high: f32 = msg![env; view maximumZoomScale];
        assert_eq!((low, high), (0.5, 2.0));
        release(env, view);
    });
}

#[test]
fn phase24_shadow_alpha_and_state() {
    with_guest_test(|env| {
        use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
        let data = env.mem.alloc(32);
        env.mem.bytes_at_mut(data.cast(), 32).fill(0);
        let create = api(env, "_CGBitmapContextCreate");
        let ctx: id = create.call_from_host(env, (data, 7u32, 4u32, 8u32, 8u32, nil, 7u32));
        let offset = CGSize { width: 2.0, height: 1.0 };
        let rect = CGRect { origin: CGPoint { x: 1.0, y: 1.0 }, size: CGSize { width: 1.0, height: 1.0 } };
        let _: () = api(env, "_CGContextSetRGBFillColor").call_from_host(env, (ctx, 1.0f32, 0.0f32, 0.0f32, 1.0f32));
        let _: () = api(env, "_CGContextSaveGState").call_from_host(env, (ctx,));
        let _: () = api(env, "_CGContextSetShadow").call_from_host(env, (ctx, offset, 0.0f32));
        let fill = api(env, "_CGContextFillRect");
        let _: () = fill.call_from_host(env, (ctx, rect));
        let pixels = env.mem.bytes_at(data.cast(), 32);
        assert_eq!(pixels[17], 255);
        assert_eq!(pixels[11], 85);
        assert_eq!(pixels.iter().filter(|&&v| v != 0).count(), 2);
        let _: () = api(env, "_CGContextRestoreGState").call_from_host(env, (ctx,));
        env.mem.bytes_at_mut(data.cast(), 32).fill(0);
        let _: () = fill.call_from_host(env, (ctx, rect));
        assert_eq!(env.mem.bytes_at(data.cast(), 32)[11], 0);
        let _: () = api(env, "_CGContextRelease").call_from_host(env, (ctx,));
        env.mem.free(data);
    });
}

#[test]
fn phase24_shadow_color_lifetime_clip_and_disable() {
    with_guest_test(|env| {
        use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
        let data = env.mem.alloc(32);
        env.mem.bytes_at_mut(data.cast(), 32).fill(0);
        let space: id = api(env, "_CGColorSpaceCreateDeviceRGB").call_from_host(env, ());
        let create = api(env, "_CGBitmapContextCreate");
        let ctx: id = create.call_from_host(env, (data, 6u32, 1u32, 8u32, 32u32, space, 1u32));
        let _: () = api(env, "_CGColorSpaceRelease").call_from_host(env, (space,));
        let red: id = api(env, "_CGColorCreateGenericRGB").call_from_host(env, (1.0f32, 0.0f32, 0.0f32, 1.0f32));
        let offset = CGSize {width: 2.0, height: 0.0};
        let shadow = api(env, "_CGContextSetShadowWithColor");
        let _: () = shadow.call_from_host(env, (ctx, offset, 0.0f32, red));
        let _: () = api(env, "_CGColorRelease").call_from_host(env, (red,));
        let _: () = api(env, "_CGContextSetRGBFillColor").call_from_host(env, (ctx, 0.0f32, 1.0f32, 0.0f32, 0.5f32));
        let rect = |x| CGRect { origin: CGPoint {x, y: 0.0}, size: CGSize {width: 1.0, height: 1.0} };
        let _: () = api(env, "_CGContextSaveGState").call_from_host(env, (ctx,));
        let _: () = api(env, "_CGContextClipToRect").call_from_host(env, (ctx, rect(2.0)));
        let fill = api(env, "_CGContextFillRect");
        let _: () = fill.call_from_host(env, (ctx, rect(0.0)));
        let px = env.mem.bytes_at(data.cast(), 32);
        assert_eq!(&px[..4], &[0; 4]);
        assert!(px[8].abs_diff(127) <= 1);
        assert_eq!(&px[9..12], &[0, 0, 127]);
        let _: () = api(env, "_CGContextRestoreGState").call_from_host(env, (ctx,));
        let _: () = shadow.call_from_host(env, (ctx, offset, 0.0f32, nil));
        let _: () = fill.call_from_host(env, (ctx, rect(1.0)));
        let px = env.mem.bytes_at(data.cast(), 32);
        assert_eq!(px[7], 127);
        assert_eq!(&px[12..32], &[0; 20]);
        let _: () = api(env, "_CGContextRelease").call_from_host(env, (ctx,));
        env.mem.free(data);
    });
}

#[test]
fn phase25_kvc_sets_signed_char_without_boolean_coercion() {
    with_guest_test(|env| {
        let class: id = msg_class![env; NSObject class];
        let selector = env.objc.register_host_selector("setSignedByte:".into(), &mut env.mem);
        let output = env.mem.alloc_and_write(0u32);
        // Store the complete argument register so incorrect extension is observable.
        let code = env.mem.alloc(16).cast::<u32>();
        for (i, word) in [0xe59f_3004u32, 0xe583_2000, 0xe12f_ff1e, output.to_bits()]
            .into_iter().enumerate()
        {
            env.mem.write(code + i as u32, word);
        }
        let implementation = GuestFunction::from_addr_with_thumb_bit(code.to_bits());
        let types = env.mem.alloc_and_write_cstr(b"v12@0:4c8").cast_const();
        let add = api(env, "_class_addMethod");
        let added: bool = add.call_from_host(env, (class, selector, implementation, types));
        assert!(added);
        let object: id = msg![env; class new];
        let key = from_rust_string(env, "signedByte".into());
        for n in [-128i8, -1, 0, 1, 42, 127] {
            let number: id = msg_class![env; NSNumber numberWithChar:n];
            () = msg![env; object setValue:number forKey:key];
            assert_eq!(env.mem.read(output), n as i32 as u32);
        }
        release(env, key);
        release(env, object);
    });
}

fn install_member_fixture(env: &mut Environment, class: id, slot: crate::mem::MutPtr<u32>, digit: u32, fail: bool) {
    for (name, n) in [(".cxx_construct", digit), (".cxx_destruct", 5 - digit)] {
        let sel = env.objc.register_host_selector(name.to_owned(), &mut env.mem);
        // ARM: append a nibble to an independent witness. Return self, or nil
        // for a failing constructor. The witness survives deallocation.
        let result = if fail && name == ".cxx_construct" { 0xe3a0_0000 } else { 0xe1a0_0000 };
        let body = env.mem.alloc(32).cast::<u32>();
        let words = [0xe59f_2014, 0xe592_3000, 0xe1a0_3203, 0xe383_3000 | n,
                     0xe582_3000, result, 0xe12f_ff1e, slot.to_bits()];
        for (i, word) in words.into_iter().enumerate() {
            env.mem.write(body + i as u32, word);
        }
        let imp = GuestFunction::from_addr_with_thumb_bit(body.to_bits());
        let types = env.mem.alloc_and_write_cstr(if name == ".cxx_construct" { b"@8@0:4" } else { b"v8@0:4" }).cast_const();
        let added: bool = api(env, "_class_addMethod").call_from_host(env, (class, sel, imp, types));
        assert!(added);
    }
}

#[test]
fn phase26c_guest_cpp_members_are_local_ordered_and_optional() {
    with_guest_test(|env| {
        let root: id = msg_class![env; NSObject class];
        let child: id = msg_class![env; UIResponder class];
        let witness = env.mem.alloc_and_write(0u32);
        install_member_fixture(env, root, witness, 1, false);
        install_member_fixture(env, child, witness, 2, false);
        assert!(env.options.objc_cxx_members);
        env.options.objc_cxx_members = false;
        let off: id = msg![env; child alloc];
        release(env, off);
        assert_eq!(env.mem.read(witness), 0);
        assert_eq!(env.options.parse_argument("--objc-cxx-members"), Ok(true));
        let obj: id = msg![env; child alloc];
        assert_eq!(env.mem.read(witness), 0x12);
        release(env, obj);
        assert_eq!(env.mem.read(witness), 0x1234);
    });
}

#[test]
fn phase26c_guest_cpp_constructor_failure_destroys_only_completed_bases() {
    with_guest_test(|env| {
        let root: id = msg_class![env; NSObject class];
        let child: id = msg_class![env; UIResponder class];
        let witness = env.mem.alloc_and_write(0u32);
        install_member_fixture(env, root, witness, 1, false);
        install_member_fixture(env, child, witness, 2, true);
        env.options.objc_cxx_members = true;
        let obj: id = msg![env; child alloc];
        assert_eq!(obj, nil);
        assert_eq!(env.mem.read(witness), 0x124);
    });
}

#[test]
fn phase28_controller_cpp_members_are_local_ordered_and_optional() {
    with_guest_test(|env| {
        let root: id = msg_class![env; UIResponder class];
        let child: id = msg_class![env; UIViewController class];
        let witness = env.mem.alloc_and_write(0u32);
        install_member_fixture(env, root, witness, 1, false);
        install_member_fixture(env, child, witness, 2, false);
        assert!(env.options.objc_cxx_members);
        env.options.objc_cxx_members = false;
        let off: id = msg![env; child alloc];
        release(env, off);
        assert_eq!(env.mem.read(witness), 0);
        assert_eq!(env.options.parse_argument("--objc-cxx-members"), Ok(true));
        let obj: id = msg![env; child alloc];
        assert_eq!(env.mem.read(witness), 0x12);
        release(env, obj);
        assert_eq!(env.mem.read(witness), 0x1234);
    });
}

#[test]
fn phase28_controller_cpp_constructor_failure_destroys_only_completed_bases() {
    with_guest_test(|env| {
        let root: id = msg_class![env; UIResponder class];
        let child: id = msg_class![env; UIViewController class];
        let witness = env.mem.alloc_and_write(0u32);
        install_member_fixture(env, root, witness, 1, false);
        install_member_fixture(env, child, witness, 2, true);
        env.options.objc_cxx_members = true;
        let obj: id = msg![env; child alloc];
        assert_eq!(obj, nil);
        assert_eq!(env.mem.read(witness), 0x124);
    });
}

#[test]
fn phase26_kvc_numeric_string_uses_float_only_at_float_destination() {
    with_guest_test(|env| {
        for (method, encoding, property, scalar) in [
            ("setGridWidth:", "v12@0:4f8", "gridWidth", true),
            ("setGridHeight:", "v@:f", "gridHeight", true),
            ("setGridLabel:", "v12@0:4@8", "gridLabel", false),
        ] {
            let class: id = msg_class![env; NSObject class];
            let selector = env.objc.register_host_selector(method.into(), &mut env.mem);
            let output = env.mem.alloc_and_write(0u32);
            // Store the complete argument register so incorrect extension is observable.
            let code = env.mem.alloc(16).cast::<u32>();
            for (i, word) in [0xe59f_3004u32, 0xe583_2000, 0xe12f_ff1e, output.to_bits()]
                .into_iter().enumerate()
            {
                env.mem.write(code + i as u32, word);
            }
            let implementation = GuestFunction::from_addr_with_thumb_bit(code.to_bits());
            let types = env.mem.alloc_and_write_cstr(encoding.as_bytes()).cast_const();
            let add = api(env, "_class_addMethod");
            let added: bool = add.call_from_host(env, (class, selector, implementation, types));
            assert!(added);
            let object: id = msg![env; class new];
            let key = from_rust_string(env, property.into());
            for (text, expected) in [("4", 4.0f32), ("-3.25", -3.25), ("0", 0.0)] {
                let value = from_rust_string(env, text.into());
                () = msg![env; object setValue:value forKey:key];
                let word = if scalar { expected.to_bits() } else { value.to_bits() };
                assert_eq!(env.mem.read(output), word, "{method} with {text}");
                release(env, value);
            }
            release(env, key);
            release(env, object);
        }
    });
}

#[test]
fn phase26e_timer_guest_callback_drops_create_and_loop_owners() {
    use crate::frameworks::core_foundation::cf_allocator::kCFAllocatorDefault;
    use crate::frameworks::foundation::{ns_run_loop, ns_string};
    with_guest_test(|env| {
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let mode = ns_string::get_static_str(env, ns_run_loop::NSDefaultRunLoopMode);
        let invalidate = api(env, "_CFRunLoopTimerInvalidate");
        let drop_timer = api(env, "_CFRelease");
        let body = env.mem.alloc(40).cast::<u32>();
        // ARM callback takes timer in r0. Preserve it while invalidating, then
        // relinquish the Create reference before returning to the firing guard.
        for (i, word) in [
            0xe92d4010u32, // push {r4, lr}
            0xe1a04000,    // mov r4, r0
            0xe59f3010,    // ldr r3, [pc, #16]
            0xe12fff33,    // blx r3
            0xe1a00004,    // mov r0, r4
            0xe59f3008,    // ldr r3, [pc, #8]
            0xe12fff33,    // blx r3
            0xe8bd8010,    // pop {r4, pc}
            invalidate.to_ptr().to_bits(),
            drop_timer.to_ptr().to_bits(),
        ].into_iter().enumerate() {
            env.mem.write(body + i as u32, word);
        }
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let callback = GuestFunction::from_addr_with_thumb_bit(body.to_bits());
        let timer: id = api(env, "_CFRunLoopTimerCreate").call_from_host(env, (
            kCFAllocatorDefault, 0.0f64, 0.1f64, 0u32, 0i32, callback, MutVoidPtr::null(),
        ));
        () = api(env, "_CFRunLoopAddTimer").call_from_host(env, (run_loop, timer, mode));
        release(env, pool);
        assert!(ns_run_loop::contains_timer(env, run_loop, timer, mode));
        retain(env, timer);
        () = msg![env; timer fire];
        assert!(!ns_run_loop::contains_timer(env, run_loop, timer, mode));
        assert_eq!(env.objc.get_refcount(timer).get(), 1);
        release(env, timer);
        assert!(env.objc.get_host_object(timer).is_none());
    });
}

#[test]
fn phase26e_view_member_order_and_disabled_path() {
    with_guest_test(|env| {
        let root: id = msg_class![env; UIView class];
        let scroll: id = msg_class![env; UIScrollView class];
        let witness = env.mem.alloc_and_write(0u32);
        install_member_fixture(env, root, witness, 1, false);
        install_member_fixture(env, scroll, witness, 2, false);
        assert!(env.options.objc_cxx_members);
        env.options.objc_cxx_members = false;
        let off: id = msg![env; scroll new];
        release(env, off);
        assert_eq!(env.mem.read(witness), 0);
        env.options.objc_cxx_members = true;
        let obj: id = msg![env; scroll alloc];
        assert_eq!(env.mem.read(witness), 0x12);
        let obj: id = msg![env; obj init];
        assert_eq!(env.mem.read(witness), 0x12);
        release(env, obj);
        assert_eq!(env.mem.read(witness), 0x1234);
        env.mem.write(witness, 0);
        let plain: id = msg![env; root new];
        assert_eq!(env.mem.read(witness), 1);
        release(env, plain);
        assert_eq!(env.mem.read(witness), 0x14);
    });
}

#[test]
fn phase26e_failed_scroll_members_unwind_before_view_init() {
    with_guest_test(|env| {
        let root: id = msg_class![env; UIView class];
        let scroll: id = msg_class![env; UIScrollView class];
        let witness = env.mem.alloc_and_write(0u32);
        install_member_fixture(env, root, witness, 1, false);
        install_member_fixture(env, scroll, witness, 2, true);
        env.options.objc_cxx_members = true;
        let obj: id = msg![env; scroll alloc];
        assert_eq!(obj, nil);
        assert_eq!(env.mem.read(witness), 0x124);
    });
}

#[test]
fn phase28_guest_array_release_only_and_retained_roundtrip() {
    use crate::frameworks::core_foundation::cf_allocator::kCFAllocatorDefault;
    use crate::frameworks::foundation::ns_dictionary::CFDictionaryValueCallBacks;
    with_guest_test(|env| {
        let create = api(env, "_CFArrayCreate");
        // Callback receives allocator in r0 and value in r1. Return r1
        // from retain and count each release in the guest-owned slot.
        let words = [0xe1a00001u32,0xe12fff1e,0xe5912000,0xe2822001,0xe5812000,0xe12fff1e];
        let code=env.mem.alloc(24).cast::<u32>();
        for (i,word) in words.into_iter().enumerate() { env.mem.write(code + i as u32,word); }
        let counter=env.mem.alloc_and_write(0u32);
        let slots = env.mem.alloc_and_write(counter);
        for copy in [false,true] {
            let cb=env.mem.alloc_and_write(CFDictionaryValueCallBacks {
                version:0, retain:if copy {GuestFunction::from_addr_with_thumb_bit(code.to_bits())} else {GuestFunction::null_ptr()},
                release:GuestFunction::from_addr_with_thumb_bit(code.to_bits()+8),
                copy_desc:GuestFunction::null_ptr(), equal:GuestFunction::null_ptr()
            });
            let a:id=create.call_from_host(env,(kCFAllocatorDefault,slots,1i32,cb));
            env.mem.free(cb.cast());
            let v:id=msg![env; a objectAtIndex:0u32];
            assert_eq!(v.to_bits(),counter.to_bits());
            release(env,a);
        }
        assert_eq!(env.mem.read(counter),2);
        let value: id = msg_class![env; NSObject new];
        let owned_slots=env.mem.alloc_and_write(value);
        let (_,crate::dyld::HostConstant::Custom(make)) =
            &crate::frameworks::core_foundation::cf_array::CONSTANTS[0] else { unreachable!() };
        let table = make(env);
        let a:id = create.call_from_host(env,(kCFAllocatorDefault,owned_slots,1i32,table));
        assert_eq!(env.objc.get_refcount(value).get(),2);
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let range = crate::frameworks::foundation::NSRange { location:0, length:1 };
        let slice: id = msg![env; a subarrayWithRange:range];
        assert_eq!(env.objc.get_refcount(value).get(),3);
        release(env,a);
        assert_eq!(env.objc.get_refcount(value).get(),2);
        let found: u32 = msg![env; slice indexOfObject:value];
        assert_eq!(found,0);
        release(env,pool);
        assert_eq!(env.objc.get_refcount(value).get(),1);
        release(env,value);
        env.mem.free(owned_slots.cast());

        env.mem.free(slots.cast());
        env.mem.free(counter.cast());
        env.mem.free(code.cast());
    });
}

#[test]
fn phase28_nonobject_cf_slice_pins_release_only_storage() {
    use crate::frameworks::core_foundation::cf_allocator::kCFAllocatorDefault;
    use crate::frameworks::foundation::{NSRange, ns_dictionary::CFDictionaryValueCallBacks};
    with_guest_test(|env| {
        let create = api(env, "_CFArrayCreate");
        let words = [0xe5912000u32,0xe2822001,0xe5812000,0xe12fff1e,
                     0xe5900000,0xe5911000,0xe1500001,0x03a00001,0x13a00000,0xe12fff1e];
        let code=env.mem.alloc(40).cast::<u32>();
        for (i,word) in words.into_iter().enumerate() { env.mem.write(code + i as u32,word); }
        let counter=env.mem.alloc_and_write(0u32);
        let other=env.mem.alloc_and_write(0u32);
        let slots=env.mem.alloc_and_write(counter);
        let cb=env.mem.alloc_and_write(CFDictionaryValueCallBacks {
            version:0, retain:GuestFunction::null_ptr(),
            release:GuestFunction::from_addr_with_thumb_bit(code.to_bits()),
            copy_desc:GuestFunction::null_ptr(),
            equal:GuestFunction::from_addr_with_thumb_bit(code.to_bits()+16)
        });
        let a:id=create.call_from_host(env,(kCFAllocatorDefault,slots,1i32,cb));
        env.mem.free(cb.cast());
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let range = NSRange { location:0,length:1 };
        let sub: id = msg![env; a subarrayWithRange:range];
        release(env,a);
        assert_eq!(env.mem.read(counter),0);
        let ptr: id = other.cast();
        let idx: u32 = msg![env; sub indexOfObject:ptr];
        assert_eq!(idx,0);
        env.mem.write(other,1);
        let found: bool = msg![env; sub containsObject:ptr];
        assert!(!found);
        release(env,pool);
        assert_eq!(env.mem.read(counter),1);
        env.mem.free(other.cast());
        env.mem.free(counter.cast());
        env.mem.free(slots.cast());
        env.mem.free(code.cast());
    });
}
