/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSLocale`.

use super::{ns_array, ns_string};
use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::core_foundation::cf_locale::{
    kCFLocaleCountryCode, kCFLocaleIdentifier, kCFLocaleLanguageCode,
};
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject, NSZonePtr,
};
use crate::window::{get_preferred_country_codes, get_preferred_language_codes};
use crate::Environment;

const NSLocaleCountryCode: &str = "NSLocaleCountryCode";
const NSLocaleLanguageCode: &str = "NSLocaleLanguageCode";
const NSLocaleVariantCode: &str = "NSLocaleVariantCode";
const NSLocaleIdentifier: &str = "NSLocaleIdentifier";

const METRIC: &str = "kCFLocaleUsesMetricSystemKey";
const SYSTEM: &str = "kCFLocaleMeasurementSystemKey";

pub const CONSTANTS: ConstantExports = &[
    ("_NSLocaleUsesMetricSystem", HostConstant::NSString(METRIC)),
    ("_NSLocaleMeasurementSystem", HostConstant::NSString(SYSTEM)),
    ("_kCFLocaleUsesMetricSystem", HostConstant::NSString(METRIC)),
    ("_kCFLocaleMeasurementSystem", HostConstant::NSString(SYSTEM)),
    (
        "_NSLocaleCountryCode",
        HostConstant::NSString(NSLocaleCountryCode),
    ),
    (
        "_NSLocaleLanguageCode",
        HostConstant::NSString(NSLocaleLanguageCode),
    ),
    ("_NSLocaleVariantCode", HostConstant::NSString(NSLocaleVariantCode)),
    (
        "_NSLocaleIdentifier",
        HostConstant::NSString(NSLocaleIdentifier),
    ),
];

#[derive(Default)]
pub struct State {
    current_locale: Option<id>,
    system_locale: Option<id>,
    preferred_languages: Option<id>,
}
impl State {
    fn get(env: &mut Environment) -> &mut State {
        &mut env.framework_state.foundation.ns_locale
    }
}

/// Use `msg_class![env; NSLocale preferredLanguages]` rather than calling this
/// directly, because it may be slow and there is no caching.
fn get_preferred_languages(env: &mut Environment) -> Vec<String> {
    let options = env.options.as_ref();
    if let Some(ref preferred_languages) = options.preferred_languages {
        log!("The app requested your preferred languages. {:?} will reported based on your --preferred-languages= option.", preferred_languages);
        return preferred_languages.clone();
    }

    let languages = get_preferred_language_codes(env);
    if languages.is_empty() {
        let lang = "en".to_string();
        log!("The app requested your preferred languages. No information could be retrieved, so {:?} (English) will be reported.", lang);
        vec![lang]
    } else {
        log!("The app requested your preferred languages. {:?} will be reported based on your system language preferences.", languages);
        languages
    }
}

fn get_preferred_countries(env: &mut Environment) -> Vec<String> {
    let countries = get_preferred_country_codes(env);
    if countries.is_empty() {
        let country = "US".to_string();
        log!("The app requested your current locale. No country information could be retrieved, so {:?} will be reported.", country);
        vec![country]
    } else {
        log!("The app requested your current locale. {:?} will be reported based on your system region settings.", countries);
        countries
    }
}

struct NSLocaleHostObject {
    /// `NSString *`
    country_code: id,
    /// `NSString *`
    language_code: id,
}
impl HostObject for NSLocaleHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSLocale: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSLocaleHostObject {
        country_code: nil,
        language_code: nil,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

// The documentation isn't clear about what the format of the strings should be,
// but Super Monkey Ball does `isEqualToString:` against "fr", "es", "de", "it"
// and "ja", and its locale detection works properly, so presumably they do not
// usually have region suffixes.
+ (id)preferredLanguages {
    if let Some(existing) = State::get(env).preferred_languages {
        existing
    } else {
        let langs = get_preferred_languages(env);
        let lang_ns_strings = langs.into_iter().map(|lang| ns_string::from_rust_string(env, lang)).collect();
        let new = ns_array::from_vec(env, lang_ns_strings);
        State::get(env).preferred_languages = Some(new);
        new
    }
}

// ISO region codes from ICU 49.1 uloc.cpp, a period approximation.
+ (id)ISOCountryCodes {
    let codes = "
        AD AE AF AG AI AL AM AN AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH
        BI BJ BL BM BN BO BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN
        CO CR CU CV CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM
        FO FR GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN
        HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP
        KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML
        MM MN MO MP MQ MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR
        NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RS RU RW SA
        SB SC SD SE SG SH SI SJ SK SL SM SN SO SR ST SV SY SZ TC TD TF TG TH TJ
        TK TL TM TN TO TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF
        WS YE YT ZA ZM ZW"
        .split_ascii_whitespace()
        .map(|s| ns_string::from_rust_string(env, s.to_owned()))
        .collect();
    let list = ns_array::from_vec(env, codes);
    autorelease(env, list)
}

+ (id)currentLocale {
    if let Some(locale) = State::get(env).current_locale {
        locale
    } else {
        let countries = get_preferred_countries(env);
        let country_code = ns_string::from_rust_string(env, countries[0].clone());
        let languages = get_preferred_languages(env);
        let language_code = ns_string::from_rust_string(env, languages[0].clone());
        let host_object = NSLocaleHostObject {
            country_code,
            language_code,
        };
        let new_locale = env.objc.alloc_object(
            this,
            Box::new(host_object),
            &mut env.mem
        );
        State::get(env).current_locale = Some(new_locale);
        new_locale
    }
}
+ (id)autoupdatingCurrentLocale {
    // TODO: autoupdating part
    msg![env; this currentLocale]
}

+ (id)systemLocale {
    if let Some(locale) = State::get(env).system_locale {
        locale
    } else {
        let host_object = NSLocaleHostObject {
            // Was confirmed on the iOS Simulator
            country_code: nil,
            language_code: nil,
        };
        let new_locale = env.objc.alloc_object(
            this,
            Box::new(host_object),
            &mut env.mem
        );
        State::get(env).system_locale = Some(new_locale);
        new_locale
    }
}

// TODO: constructors, more accessors

- (id)initWithLocaleIdentifier:(id)string { // NSString *
    let str = ns_string::to_rust_string(env, string);
    log_dbg!("[(NSLocale *){:?} initWithLocaleIdentifier:'{}']", this, str);

    // Locale identifiers commonly include a region (en_US / en-US), and may
    // include a script or variant. Older games legitimately pass those forms.
    // Keep the language and first region-like component needed by the accessors
    // we expose instead of aborting on anything other than a two-letter code.
    let (language, country) = parse_locale_identifier(&str);
    let language = ns_string::from_rust_string(env, language);
    let country = country
        .map(|country| ns_string::from_rust_string(env, country))
        .unwrap_or(nil);

    let (old_language, old_country) = {
        let host_object = env.objc.borrow_mut::<NSLocaleHostObject>(this);
        let old_language = std::mem::replace(&mut host_object.language_code, language);
        let old_country = std::mem::replace(&mut host_object.country_code, country);
        (old_language, old_country)
    };
    release(env, old_language);
    release(env, old_country);
    this
}

- (())dealloc {
    let &NSLocaleHostObject { country_code, language_code } = env.objc.borrow::<NSLocaleHostObject>(this);
    release(env, country_code);
    release(env, language_code);
    env.objc.dealloc_object(this, &mut env.mem)
}

// NSCopying implementation
- (id)copyWithZone:(NSZonePtr)_zone {
    retain(env, this)
}

- (id)localeIdentifier {
    let locale_id_key = ns_string::get_static_str(env, NSLocaleIdentifier);
    msg![env; this objectForKey:locale_id_key]
}

- (id)objectForKey:(id)key {
    let key_str: &str = &ns_string::to_rust_string(env, key);
    match key_str {
        // Note: this is not the cleanest separation between NS and CF parts
        // But it does work on the iOS Simulator
        // TODO: Define NSLocaleCountryCode _as_ kCFLocaleCountryCode
        NSLocaleCountryCode | kCFLocaleCountryCode => {
            let &NSLocaleHostObject { country_code, .. } = env.objc.borrow(this);
            country_code
        },
        // TODO: Define NSLocaleIdentifier _as_ kCFLocaleIdentifier
        NSLocaleIdentifier | kCFLocaleIdentifier => {
            let &NSLocaleHostObject { country_code, language_code } = env.objc.borrow(this);
            if language_code == nil {
                return nil;
            }
            let language = ns_string::to_rust_string(env, language_code);
            let locale_id_str = if country_code == nil {
                language.into_owned()
            } else {
                format!(
                    "{}_{}",
                    language,
                    ns_string::to_rust_string(env, country_code)
                )
            };
            let res = ns_string::from_rust_string(env, locale_id_str);
            autorelease(env, res)
        },
        NSLocaleLanguageCode | kCFLocaleLanguageCode => {
            let &NSLocaleHostObject { language_code, .. } = env.objc.borrow(this);
            language_code
        },
        // The emulated locale currently holds language and region only.
        NSLocaleVariantCode => nil,
        METRIC | SYSTEM => {
            // Mirror CFLocale's two-valued measurement model. No user
            // override is stored. Unknown regions use the metric fallback.
            let country = env.objc.borrow::<NSLocaleHostObject>(this).country_code;
            let us = country != nil && matches!(
                ns_string::to_rust_string(env, country).to_ascii_uppercase().as_str(),
                "US" | "LR" | "MM"
            );
            if key_str == METRIC {
                let metric = !us;
                msg_class![env; NSNumber numberWithBool:metric]
            } else {
                ns_string::get_static_str(env, if us { "U.S." } else { "Metric" })
            }
        },
        _ => unimplemented!()
    }
}

- (id)displayNameForKey:(id)key value:(id)value {
    if value == nil {
        return nil;
    }

    let key = ns_string::to_rust_string(env, key);
    let value_string = ns_string::to_rust_string(env, value);
    let display_name = locale_display_name(&key, &value_string);
    let result = ns_string::from_rust_string(env, display_name);
    autorelease(env, result)
}

@end

};

fn parse_locale_identifier(identifier: &str) -> (String, Option<String>) {
    let mut components = identifier
        .split(['_', '-'])
        .filter(|component| !component.is_empty());
    let language = components.next().unwrap_or("en").to_ascii_lowercase();
    let country = components
        .find(|component| component.len() == 2 || component.len() == 3)
        .map(str::to_ascii_uppercase);
    (language, country)
}

fn locale_display_name(key: &str, value: &str) -> String {
    match key {
        NSLocaleLanguageCode | kCFLocaleLanguageCode => match value.to_ascii_lowercase().as_str() {
            "de" => "German".into(),
            "en" => "English".into(),
            "es" => "Spanish".into(),
            "fr" => "French".into(),
            "it" => "Italian".into(),
            "ja" => "Japanese".into(),
            "ko" => "Korean".into(),
            "pt" => "Portuguese".into(),
            "ru" => "Russian".into(),
            "zh" => "Chinese".into(),
            _ => value.into(),
        },
        NSLocaleCountryCode | kCFLocaleCountryCode => match value.to_ascii_uppercase().as_str() {
            "AU" => "Australia".into(),
            "BR" => "Brazil".into(),
            "CA" => "Canada".into(),
            "CN" => "China".into(),
            "DE" => "Germany".into(),
            "ES" => "Spain".into(),
            "FR" => "France".into(),
            "GB" | "UK" => "United Kingdom".into(),
            "IT" => "Italy".into(),
            "JP" => "Japan".into(),
            "KR" => "South Korea".into(),
            "RU" => "Russia".into(),
            "US" => "United States".into(),
            _ => value.into(),
        },
        // A useful non-nil fallback for identifiers and less common locale
        // keys. Apps generally use this API for labels or feature selection;
        // returning the supplied locale value is preferable to aborting.
        _ => value.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        locale_display_name, parse_locale_identifier, NSLocaleCountryCode, NSLocaleLanguageCode,
    };

    #[test]
    fn parses_common_locale_identifiers() {
        assert_eq!(parse_locale_identifier("en"), ("en".into(), None));
        assert_eq!(
            parse_locale_identifier("en_US"),
            ("en".into(), Some("US".into()))
        );
        assert_eq!(
            parse_locale_identifier("pt-BR"),
            ("pt".into(), Some("BR".into()))
        );
        assert_eq!(
            parse_locale_identifier("zh-Hant-TW"),
            ("zh".into(), Some("TW".into()))
        );
    }

    #[test]
    fn supplies_common_locale_display_names_and_safe_fallbacks() {
        assert_eq!(
            locale_display_name(NSLocaleLanguageCode, "en"),
            "English"
        );
        assert_eq!(
            locale_display_name(NSLocaleCountryCode, "US"),
            "United States"
        );
        assert_eq!(
            locale_display_name("NSLocaleIdentifier", "en_US"),
            "en_US"
        );
    }
}
