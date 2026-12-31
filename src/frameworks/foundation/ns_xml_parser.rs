/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! NSXMLParser.
//!
//! "Real" iOS implementation probably uses libxml2 under the hood
//! (at least because error codes are identical to libxml,
//! at most because it does make sense).
//!
//! Our implementation is based instead on [quick-xml crate](https://docs.rs/quick-xml/latest/quick_xml) for convenience.
//! This is something to reconsider once we integrate
//! libxml dylib into the project.

use super::ns_string::{from_rust_string, get_static_str, to_rust_string};
use super::NSUInteger;
use crate::environment::Environment;
use crate::mem::ConstVoidPtr;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
    NSZonePtr, SEL,
};
use quick_xml::events::{BytesCData, BytesStart, Event};
use quick_xml::reader::Reader;

struct NSXMLParserHostObject {
    /// An internal representation of XML data to parse using NSData*
    data: id,
    /// An object conforming to NSXMLParserDelegateEventAdditions category
    /// or NSXMLParserDelegate protocol (which is equivalent)
    delegate: id,
    should_process_namespaces: bool,
    should_report_namespace_prefixes: bool,
    should_resolve_external_entities: bool,
    aborted: bool,
    /// NSError retained after the most recent failed parse. Native
    /// NSXMLParser keeps this available through `parserError`.
    parser_error: id,
}
impl HostObject for NSXMLParserHostObject {}

fn cdata_payload(event: BytesCData<'_>) -> Vec<u8> {
    event.into_inner().into_owned()
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSXMLParser: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSXMLParserHostObject {
        data: nil,
        delegate: nil,
        should_process_namespaces: false,
        should_report_namespace_prefixes: false,
        should_resolve_external_entities: false,
        aborted: false,
        parser_error: nil,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

// TODO: more init methods
// TODO: more delegate messages to support

- (id)initWithContentsOfURL:(id)url { // NSURL *
    let data: id = msg_class![env; NSData dataWithContentsOfURL:url];
    // A URL can be valid but unavailable offline. Keep the parser alive
    // so the caller can install its delegate and receive the read failure.
    if url != nil && data == nil {
        return this;
    }
    msg![env; this initWithData:data]
}

- (id)initWithData:(id)data { // NSData *
    if data == nil {
        release(env, this);
        return nil;
    }
    retain(env, data);
    env.objc.borrow_mut::<NSXMLParserHostObject>(this).data = data;
    this
}

// weak/non-retaining
- (())setDelegate:(id)delegate {
    env.objc.borrow_mut::<NSXMLParserHostObject>(this).delegate = delegate;
}
- (id)delegate {
    env.objc.borrow::<NSXMLParserHostObject>(this).delegate
}

- (())setShouldResolveExternalEntities:(bool)should {
    env.objc.borrow_mut::<NSXMLParserHostObject>(this).should_resolve_external_entities = should;
}
- (())setShouldProcessNamespaces:(bool)should {
    env.objc.borrow_mut::<NSXMLParserHostObject>(this).should_process_namespaces = should;
}
- (())setShouldReportNamespacePrefixes:(bool)should {
    env.objc.borrow_mut::<NSXMLParserHostObject>(this).should_report_namespace_prefixes = should;
}
- (bool)shouldResolveExternalEntities {
    env.objc.borrow::<NSXMLParserHostObject>(this).should_resolve_external_entities
}
- (bool)shouldProcessNamespaces {
    env.objc.borrow::<NSXMLParserHostObject>(this).should_process_namespaces
}
- (bool)shouldReportNamespacePrefixes {
    env.objc.borrow::<NSXMLParserHostObject>(this).should_report_namespace_prefixes
}

- (())abortParsing {
    env.objc.borrow_mut::<NSXMLParserHostObject>(this).aborted = true;
}

- (bool)parse {
    let previous_error = {
        let host = env.objc.borrow_mut::<NSXMLParserHostObject>(this);
        host.aborted = false;
        std::mem::replace(&mut host.parser_error, nil)
    };
    release(env, previous_error);
    let data = env.objc.borrow::<NSXMLParserHostObject>(this).data;
    let length: NSUInteger = msg![env; data length];
    let bytes: &[u8] = if length == 0 {
        &[]
    } else {
        let bytes: ConstVoidPtr = msg![env; data bytes];
        env.mem.bytes_at(bytes.cast(), length)
    };

    // TODO: support partial parsing of XML
    let mut reader = Reader::from_reader(bytes);
    // TODO: parse and send delegate messages in one pass
    let mut events = Vec::new();
    let mut parse_failure = if length == 0 {
        Some((0, String::from("Unavailable or empty XML input")))
    } else {
        None
    };
    let mut open_elements = 0u32;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => {
                if open_elements != 0 {
                    parse_failure = Some((
                        reader.error_position(),
                        format!("unexpected end of document with {open_elements} open element(s)"),
                    ));
                }
                break;
            },
            Ok(e) => {
                // Report malformed guest data through parserError. Raw CDATA
                // stays binary for delegates implementing foundCDATA:.
                let invalid = match &e {
                    Event::Text(t) | Event::Comment(t) => t.decode().err().map(|e| e.to_string()),
                    Event::Start(t) | Event::Empty(t) => {
                        std::str::from_utf8(t.as_ref()).err().map(|e| e.to_string())
                            .or_else(|| t.attributes().find_map(|a| match a {
                                Ok(a) => a.unescape_value().err().map(|e| e.to_string()),
                                Err(e) => Some(e.to_string()),
                            }))
                    }
                    Event::End(t) => std::str::from_utf8(t.name().as_ref()).err().map(|e| e.to_string()),
                    _ => None,
                };
                if let Some(error) = invalid {
                    parse_failure = Some((reader.buffer_position(), error));
                    break;
                }
                match &e {
                    Event::Start(_) => open_elements += 1,
                    Event::End(_) => open_elements = open_elements.saturating_sub(1),
                    _ => {},
                }
                events.push(e.into_owned()); // TODO: avoid copying
            },
            Err(e) => {
                parse_failure = Some((reader.error_position(), e.to_string()));
                break;
            },
        }
    }

    let end_position = reader.buffer_position();
    let (delegate, should_process_namespaces) = {
        let host = env.objc.borrow::<NSXMLParserHostObject>(this);
        (host.delegate, host.should_process_namespaces)
    };
    let sel: SEL = env
        .objc
        .register_host_selector("parserDidStartDocument:".to_string(), &mut env.mem);
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    if responds {
        () = msg![env; delegate parserDidStartDocument:this];
    }
    if env.objc.borrow::<NSXMLParserHostObject>(this).aborted {
        return false;
    }
    for event in events {
        match event {
            Event::Empty(e) => {
                let name_bytes = if should_process_namespaces {
                    e.local_name().as_ref().to_vec()
                } else {
                    e.name().as_ref().to_vec()
                };
                let name = String::from_utf8(name_bytes).unwrap();
                let name: id = from_rust_string(env, name);
                let name = autorelease(env, name);
                let sel: SEL = env
                    .objc
                    .register_host_selector(
                        "parser:didStartElement:namespaceURI:qualifiedName:attributes:".to_string(),
                        &mut env.mem
                    );
                let responds: bool = msg![env; delegate respondsToSelector:sel];
                if responds {
                    let dict = build_attributes_dict(env, e);
                    () = msg![env; delegate parser:this
                                   didStartElement:name
                                      namespaceURI:nil
                                     qualifiedName:nil
                                        attributes:dict];
                }
                if env.objc.borrow::<NSXMLParserHostObject>(this).aborted {
                    return false;
                }
                let sel: SEL = env
                    .objc
                    .register_host_selector(
                        "parser:didEndElement:namespaceURI:qualifiedName:".to_string(),
                        &mut env.mem
                    );
                let responds: bool = msg![env; delegate respondsToSelector:sel];
                if responds {
                    () = msg![env; delegate parser:this
                                     didEndElement:name
                                      namespaceURI:nil
                                     qualifiedName:nil];
                }
            }
            Event::Text(e) => {
                let text = e.decode().unwrap().to_string();
                // FIXME: skipping the end of the parsed string?
                if text != "\0" {
                    let sel: SEL = env
                        .objc
                        .register_host_selector("parser:foundCharacters:".to_string(), &mut env.mem);
                    let responds: bool = msg![env; delegate respondsToSelector:sel];
                    if responds {
                        let chars = from_rust_string(env, text);
                        let chars = autorelease(env, chars);
                        () = msg![env; delegate parser:this foundCharacters:chars];
                    }
                }
            }
            Event::Start(e) => {
                let name_bytes = if should_process_namespaces {
                    e.local_name().as_ref().to_vec()
                } else {
                    e.name().as_ref().to_vec()
                };
                let name = String::from_utf8(name_bytes).unwrap();
                let sel: SEL = env
                    .objc
                    .register_host_selector(
                        "parser:didStartElement:namespaceURI:qualifiedName:attributes:".to_string(),
                        &mut env.mem
                    );
                let responds: bool = msg![env; delegate respondsToSelector:sel];
                if responds {
                    let name: id = from_rust_string(env, name);
                    let name = autorelease(env, name);
                    let dict = build_attributes_dict(env, e);
                    () = msg![env; delegate parser:this
                                   didStartElement:name
                                      namespaceURI:nil
                                     qualifiedName:nil
                                        attributes:dict];
                }
            }
            Event::End(e) => {
                let name_bytes = if should_process_namespaces {
                    e.local_name().as_ref().to_vec()
                } else {
                    e.name().as_ref().to_vec()
                };
                let name = String::from_utf8(name_bytes).unwrap();
                let sel: SEL = env
                    .objc
                    .register_host_selector(
                        "parser:didEndElement:namespaceURI:qualifiedName:".to_string(),
                        &mut env.mem
                    );
                let responds: bool = msg![env; delegate respondsToSelector:sel];
                if responds {
                    let name: id = from_rust_string(env, name);
                    let name = autorelease(env, name);
                    () = msg![env; delegate parser:this
                                     didEndElement:name
                                      namespaceURI:nil
                                     qualifiedName:nil];
                }
            }
            Event::CData(e) => {
                let sel: SEL = env
                    .objc
                    .register_host_selector("parser:foundCDATA:".to_string(), &mut env.mem);
                let responds: bool = msg![env; delegate respondsToSelector:sel];
                if responds {
                    let payload = cdata_payload(e);
                    let data: id = if payload.is_empty() {
                        msg_class![env; NSData data]
                    } else {
                        let length: NSUInteger = payload.len().try_into().unwrap();
                        let bytes = env.mem.alloc(length);
                        env.mem
                            .bytes_at_mut(bytes.cast(), length)
                            .copy_from_slice(&payload);
                        let bytes_const = bytes.cast_const();
                        let data: id = msg_class![env; NSData dataWithBytes:bytes_const length:length];
                        env.mem.free(bytes.cast());
                        data
                    };
                    () = msg![env; delegate parser:this foundCDATA:data];
                } else {
                    let sel: SEL = env
                        .objc
                        .register_host_selector("parser:foundCharacters:".to_string(), &mut env.mem);
                    let responds: bool = msg![env; delegate respondsToSelector:sel];
                    if responds {
                        let text = match e.decode() {
                            Ok(text) => from_rust_string(env, text.into_owned()),
                            Err(error) => {
                                parse_failure = Some((end_position, error.to_string()));
                                break;
                            }
                        };
                        let text = autorelease(env, text);
                        () = msg![env; delegate parser:this foundCharacters:text];
                    }
                }
            }
            Event::Comment(e) => {
                let comment = e.decode().unwrap().to_string();
                let sel: SEL = env
                    .objc
                    .register_host_selector("parser:foundComment:".to_string(), &mut env.mem);
                let responds: bool = msg![env; delegate respondsToSelector:sel];
                if responds {
                    let comment = from_rust_string(env, comment);
                    let comment = autorelease(env, comment);
                    () = msg![env; delegate parser:this foundComment:comment];
                }
            }
            // The document type itself is not a child element. In the
            // default non-resolving mode, an external subset is metadata
            // only. Never dereference its URI or expand entity definitions.
            Event::DocType(ref decl)
                if !env.objc.borrow::<NSXMLParserHostObject>(this).should_resolve_external_entities
                    && !decl.as_ref().contains(&b'[') => {}
            Event::Decl(_) => {
                let sel: SEL = env
                    .objc
                    .register_host_selector("parser:foundElementDeclarationWithName:model:".to_string(), &mut env.mem);
                let responds: bool = msg![env; delegate respondsToSelector:sel];
                assert!(!responds); // TODO
            }
            e => unimplemented!("{:?}", e)
        }
        if env.objc.borrow::<NSXMLParserHostObject>(this).aborted {
            return false;
        }
    }
    if let Some((position, description)) = parse_failure {
        log!(
            "NSXMLParser failed at byte {}: {}",
            position,
            description
        );
        let domain = get_static_str(env, "NSXMLParserErrorDomain");
        // The underlying parser is not libxml, so do not fabricate a precise
        // libxml error code. Code 1 is the historical generic parser-error
        // value; the bounded log retains the useful host detail.
        let error: id = msg_class![env; NSError errorWithDomain:domain code:1i32 userInfo:nil];
        retain(env, error);
        env.objc.borrow_mut::<NSXMLParserHostObject>(this).parser_error = error;

        let sel = env.objc.register_host_selector(
            "parser:parseErrorOccurred:".to_string(),
            &mut env.mem,
        );
        let responds: bool = msg![env; delegate respondsToSelector:sel];
        if responds {
            () = msg![env; delegate parser:this parseErrorOccurred:error];
        }
        return false;
    }
    let sel: SEL = env
        .objc
        .register_host_selector("parserDidEndDocument:".to_string(), &mut env.mem);
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    if responds {
        () = msg![env; delegate parserDidEndDocument:this];
    }
    true
}

- (id)parserError {
    env.objc.borrow::<NSXMLParserHostObject>(this).parser_error
}

- (())dealloc {
    let &NSXMLParserHostObject { data, parser_error, .. } = env.objc.borrow(this);
    release(env, data);
    release(env, parser_error);
    env.objc.dealloc_object(this, &mut env.mem);
}

@end

};

/// A helper function to build an attributes NSDictionary from an XML tag.
/// Each key/value pair is copied and retained in the dict.
fn build_attributes_dict(env: &mut Environment, e: BytesStart) -> id {
    let pairs = e.attributes().map(|a| a.unwrap()).map(|a| {
        (
            // Attribute dictionary keys are qualified names. Using local names
            // would collapse distinct attributes such as label and x:label.
            String::from_utf8(a.key.as_ref().to_vec()).unwrap(),
            a.unescape_value().unwrap().to_string(),
        )
    });
    let dict: id = msg_class![env; NSMutableDictionary new];
    for (x, y) in pairs {
        let key = from_rust_string(env, x);
        let val = from_rust_string(env, y);
        () = msg![env; dict setObject:val forKey:key];
        release(env, key);
        release(env, val);
    }
    log_dbg!("attributes {}", {
        let desc = msg![env; dict description];
        to_rust_string(env, desc)
    });
    // TODO: return an immutable copy
    autorelease(env, dict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_255_cdata_delegate_payload_preserves_raw_bytes() {
        let mut reader = Reader::from_str("<root><![CDATA[Potty <&> Racers]]></root>");
        loop {
            match reader.read_event().unwrap() {
                Event::CData(event) => {
                    assert_eq!(cdata_payload(event), b"Potty <&> Racers");
                    break;
                }
                Event::Eof => panic!("CDATA event was not produced"),
                _ => {}
            }
        }
    }

    #[test]
    fn phase5_xml_delegate_preserves_distinct_qualified_attribute_keys() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for xml in [
            r#"<g xmlns:inkscape="urn:a" xmlns:b="urn:b" label="base" inkscape:label="physics:hero" b:label="B&amp;C"/>"#,
            r#"<g xmlns:inkscape="urn:a" xmlns:b="urn:b" label="base" inkscape:label="physics:hero" b:label="B&amp;C"></g>"#,
        ] {
            let mut reader = Reader::from_str(xml);
            let event = match reader.read_event().unwrap() {
                Event::Start(e) | Event::Empty(e) => e,
                _ => unreachable!(),
            };
            let attrs = build_attributes_dict(env, event);
            for (key, expected) in [
                ("inkscape:label", "physics:hero"),
                ("label", "base"),
                ("b:label", "B&C"),
                ("xmlns:inkscape", "urn:a"),
            ] {
                let field = get_static_str(env, key);
                let value: id = msg![env; attrs objectForKey:field];
                assert_ne!(value, nil, "missing {key}");
                assert_eq!(to_rust_string(env, value), expected);
            }
        }
        release(env, pool);
    }

    #[test]
    fn namespace_configuration_is_stable_per_parser() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let parser: id = msg_class![env; NSXMLParser new];
        () = msg![env; parser setShouldProcessNamespaces:true];
        () = msg![env; parser setShouldReportNamespacePrefixes:true];
        () = msg![env; parser setShouldResolveExternalEntities:true];
        let process: bool = msg![env; parser shouldProcessNamespaces];
        let report: bool = msg![env; parser shouldReportNamespacePrefixes];
        let resolve: bool = msg![env; parser shouldResolveExternalEntities];
        assert!(process && report && resolve);
        release(env, parser);
    }

    #[test]
    fn stale_abort_flag_is_reset_by_a_new_parse() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let xml = b"<root />";
        let length = xml.len() as u32;
        let bytes = env.mem.alloc(length);
        env.mem
            .bytes_at_mut(bytes.cast(), length)
            .copy_from_slice(xml);
        let bytes = bytes.cast_const();
        let data: id = msg_class![env; NSData dataWithBytes:bytes length:length];
        let parser: id = msg_class![env; NSXMLParser alloc];
        let parser: id = msg![env; parser initWithData:data];
        () = msg![env; parser abortParsing];
        // A new parse resets a prior, out-of-callback abort just as native
        // NSXMLParser does; callback-triggered abort behavior is exercised by
        // the state checks in the event loop.
        let parsed: bool = msg![env; parser parse];
        assert!(parsed);
        release(env, parser);
    }

    #[test]
    fn phase6_external_doctype_is_metadata_with_resolution_disabled() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(4096);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 4096;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for (xml, ok) in [
            (r#"<!DOCTYPE map SYSTEM "https://invalid.invalid/map.dtd"><map><layer/></map>"#, true),
            (r#"<!DOCTYPE map SYSTEM "https://invalid.invalid/map.dtd"><map>"#, false),
        ] {
            let len = xml.len() as u32;
            let bytes = env.mem.alloc(len);
            env.mem.bytes_at_mut(bytes.cast(), len).copy_from_slice(xml.as_bytes());
            let data: id = msg_class![env; NSData dataWithBytes:(bytes.cast_const()) length:len];
            env.mem.free(bytes);
            let parser: id = msg_class![env; NSXMLParser alloc];
            let parser: id = msg![env; parser initWithData:data];
            let resolve: bool = msg![env; parser shouldResolveExternalEntities];
            assert!(!resolve);
            let parsed: bool = msg![env; parser parse];
            let error: id = msg![env; parser parserError];
            assert_eq!(parsed, ok);
            assert_eq!(error == nil, ok);
            release(env, parser);
        }
        release(env, pool);
    }

    #[test]
    fn unavailable_url_reports_failure_at_parse() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(4096);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 4096;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = get_static_str(env, "https://offline.invalid/missing.xml");
        let url: id = msg_class![env; NSURL URLWithString:path];
        let parser: id = msg_class![env; NSXMLParser alloc];
        let initialized: id = msg![env; parser initWithContentsOfURL:url];
        assert_eq!(parser, initialized);
        () = msg![env; parser setDelegate:nil];
        let parsed: bool = msg![env; parser parse];
        let error: id = msg![env; parser parserError];
        assert!(!parsed && error != nil);
        release(env, parser);
        release(env, pool);
    }

    #[test]
    fn dev_244_malformed_xml_returns_false_and_persists_parser_error() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(1024);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 1024;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for xml in [b"<root>".as_slice(), b"<r>\xff</r>", b"<r a='&bogus;'/>", b"<\xff/>"] {
            let length = xml.len() as u32;
            let bytes = env.mem.alloc(length);
            env.mem.bytes_at_mut(bytes.cast(), length).copy_from_slice(xml);
            let data: id = msg_class![env; NSData dataWithBytes:(bytes.cast_const()) length:length];
            let parser: id = msg_class![env; NSXMLParser alloc];
            let parser: id = msg![env; parser initWithData:data];

            let parsed: bool = msg![env; parser parse];
            assert!(!parsed);
            let error: id = msg![env; parser parserError];
            assert_ne!(error, nil);

            release(env, parser);
            env.mem.free(bytes.cast());
        }
        release(env, pool);
    }
}
