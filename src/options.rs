/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Parsing and management of user-configurable options, e.g. for input methods.

use crate::gles::GLESImplementation;
use crate::window::{DeviceFamily, DeviceOrientation};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::net::{SocketAddr, ToSocketAddrs};
use std::num::NonZeroU32;
use std::path::PathBuf;

pub const OPTIONS_HELP: &str =
    include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/OPTIONS_HELP.txt"));

/// Game controller button for `--button-to-touch=` option.
#[derive(Copy, Clone, Hash, PartialEq, Eq, Debug)]
pub enum Button {
    DPadLeft,
    DPadUp,
    DPadRight,
    DPadDown,
    Start,
    A,
    B,
    X,
    Y,
    LeftShoulder,
}

/// Selects the bounded, package-focused Level 3 provenance probes. These are
/// deliberately separate from the general flight recorder: ordinary apps do
/// not pay for the focused campaign, and the Swordigo class-availability
/// experiment cannot be confused with passive observation.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum DiagnosticCampaign {
    #[default]
    Off,
    Level3Provenance,
    SwordigoUIDocument,
}

impl DiagnosticCampaign {
    pub fn is_enabled(self) -> bool {
        self != Self::Off
    }

    pub fn is_intervention(self) -> bool {
        self == Self::SwordigoUIDocument
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Level3Provenance => "level3-provenance",
            Self::SwordigoUIDocument => "swordigo-uidocument",
        }
    }
}

/// Selects the ordinary `NSUserDefaults` property-list contract or its
/// explicit diagnostic rollback. The native-qualified snapshot/mutable-reload
/// behavior is the default for every application; `Baseline` remains only for
/// controlled reversal and regression diagnosis.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum UserDefaultsCompatibilityProfile {
    Baseline,
    #[default]
    Rfq10B500OldLinkedV1,
}

/// Selects the safer substitute OpenFeint path or explicit guest OpenFeint
/// class loading.
///
/// `Baseline` is the default for every application and retains the substitute
/// fake-class behavior. `GuestLocalInitV1` permits original guest OpenFeint
/// classes only when explicitly selected. Network access remains controlled
/// independently and is off by default.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub enum OpenFeintCompatibilityProfile {
    #[default]
    Baseline,
    GuestLocalInitV1,
}

impl OpenFeintCompatibilityProfile {
    pub fn guest_local_init(self) -> bool {
        self == Self::GuestLocalInitV1
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::GuestLocalInitV1 => "guest-local-init-v1",
        }
    }
}

impl UserDefaultsCompatibilityProfile {
    pub fn rfq_snapshot_and_mutable_reload(self) -> bool {
        self == Self::Rfq10B500OldLinkedV1
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Rfq10B500OldLinkedV1 => "rfq-10b500-old-linked-v1",
        }
    }
}

/// Struct containing all user-configurable options.
#[derive(Clone)]
pub struct Options {
    pub diagnostics: bool,
    explicit_flight_recorder: bool,
    pub diagnostic_campaign: DiagnosticCampaign,
    pub diagnostic_watch_addresses: Vec<u32>,
    pub user_defaults_compatibility_profile: UserDefaultsCompatibilityProfile,
    pub openfeint_compatibility_profile: OpenFeintCompatibilityProfile,
    pub fullscreen: bool,
    pub device_family: Option<DeviceFamily>,
    pub initial_orientation: DeviceOrientation,
    /// Experimental comparison for games rotating their own GL drawing.
    pub align_controller_orientation: bool,
    /// Opt-in early layout for a pending change of drawable orientation at launch.
    pub layout_swapped_drawable: bool,
    /// Preserve an explicit or landscape-only launch direction across a portrait fallback.
    pub keep_launch_landscape: bool,
    pub rotate_indexed_window: bool,
    pub fit_legacy_gl_root: bool,
    pub resize_flexible_views: bool,
    pub objc_cxx_members: bool,
    pub weak_class_refs: bool,
    pub direct_instances: bool,
    /// Diagnostic only. Hold the first landscape splash direction until game output.
    pub stable_launch_art: bool,
    /// Default Back control on pushed navigation screens.
    pub navigation_back_control: bool,
    /// Treat a missing argument to plain compare: as unequal.
    pub compare_missing_string: bool,
    pub test_mutable_split: bool,
    /// Expose programmable rendering. Enabled on both platforms by default.
    pub test_es2: bool,
    pub native_es2: bool,
    #[cfg(windows)]
    pub test_palette: bool,
    pub test_wrapper_detach: bool,
    pub test_mounted_layout: bool,
    pub test_move_callbacks: bool,
    #[cfg(windows)]
    pub test_nav_art: bool,
    pub test_button_pan: bool,
    #[cfg(windows)]
    pub test_zero_width: bool,
    #[cfg(windows)]
    pub test_bundle_cache: bool,
    #[cfg(windows)]
    pub test_text_inset: bool,
    #[cfg(windows)]
    pub test_omit_controller: bool,
    #[cfg(windows)]
    pub test_nil_plist: bool,
    #[cfg(windows)]
    pub test_embedded_load: bool,
    #[cfg(windows)]
    pub test_web_policy: bool,
    #[cfg(windows)]
    pub test_resource_cwd: bool,
    #[cfg(windows)]
    pub test_unpaired_view_commit: bool,
    #[cfg(windows)]
    pub test_clear_on_alloc: bool,
    /// Windows experiment for launch geometry sampled before the first frame.
    #[cfg(windows)]
    pub layout_visible_window: bool,
    #[cfg(windows)]
    pub launch_rotation_events: bool,
    // The host-limit comparison override is only parsed on Windows.
    pub trial_texture_limit: bool,
    pub limited_npot: bool,
    pub preserve_controller_geometry: bool,
    pub scale_hack: NonZeroU32,
    pub deadzone: f32,
    pub analog_stick_tilt_controls: bool,
    pub x_tilt_range: f32,
    pub y_tilt_range: f32,
    pub x_tilt_offset: f32,
    pub y_tilt_offset: f32,
    pub button_to_touch: HashMap<Button, (f32, f32)>,
    pub dpad_to_touch: Option<(f32, f32, f32, f32)>,
    pub stick_to_touch: Option<(f32, f32, f32, f32)>,
    pub stabilize_virtual_cursor: Option<(f32, f32)>,
    pub gles1_implementation: Option<GLESImplementation>,
    pub direct_memory_access: bool,
    pub gdb_listen_addrs: Option<Vec<SocketAddr>>,
    pub preferred_languages: Option<Vec<String>>,
    pub headless: bool,
    pub print_fps: bool,
    /// Diagnostic-only synthetic display exercise. Never starts the selected guest.
    pub display_self_test: bool,
    pub display_trace: bool,
    pub fps_limit: Option<f64>,
    pub force_composition: bool,
    pub network_access: bool,
    pub popup_errors: bool,
    pub dumping_options: DumpingOptions,
    pub dumping_file: PathBuf,
    pub ignore_gl_errors: bool,
    pub zero_stack_after_guest_to_host_call: Option<u32>,
}

impl Options {
    pub(crate) fn active_write_watches(&self) -> &[u32] {
        if self.diagnostics { &self.diagnostic_watch_addresses } else { &[] }
    }

    /// Record only emulator switches. Never include file paths or guest values.
    pub(crate) fn resolved_summary(&self) -> String {
        #[cfg(windows)]
        let trials = [
            ("desktop_es2", self.test_es2 && !self.native_es2),
            ("es1_only", !self.test_es2),
            ("test_palette", self.test_palette),
            ("test_nav_art", self.test_nav_art),
            ("test_zero_width", self.test_zero_width),
            ("test_bundle_cache", self.test_bundle_cache),
            ("test_text_inset", self.test_text_inset),
            ("test_omit_controller", self.test_omit_controller),
            ("test_nil_plist", self.test_nil_plist),
            ("test_embedded_load", self.test_embedded_load),
            ("test_web_policy", self.test_web_policy),
            ("test_resource_cwd", self.test_resource_cwd),
            ("test_unpaired_view_commit", self.test_unpaired_view_commit),
            ("test_clear_on_alloc", self.test_clear_on_alloc),
            ("layout_visible_window", self.layout_visible_window),
            ("launch_rotation_events", self.launch_rotation_events),
        ]
        .into_iter()
        .filter_map(|(name, enabled)| enabled.then_some(name))
        .collect::<Vec<_>>()
        .join(",");
        #[cfg(not(windows))]
        let trials = String::new();
        format!(
            "device={:?} orientation={:?} es2={} defaults={} social={} fps={:?} campaign={} diagnostics={} memory={} navigation={} geometry={} align={} swapped={} landscape={} indexed={} fit={} flexible={} stable={} gl_ignore={} clear_stack={:?} renderer_request={} locale_override={} tilt={},{},{},{} controls={},{},{},{},{},{} desktop_trials={}",
            self.device_family, self.initial_orientation,
            if self.native_es2 { "native" } else if self.test_es2 { "desktop" } else { "off" },
            self.user_defaults_compatibility_profile.as_str(),
            self.openfeint_compatibility_profile.as_str(), self.fps_limit,
            self.diagnostic_campaign.as_str(), self.diagnostics,
            self.direct_memory_access && self.active_write_watches().is_empty(),
            self.navigation_back_control, self.preserve_controller_geometry,
            self.align_controller_orientation, self.layout_swapped_drawable,
            self.keep_launch_landscape, self.rotate_indexed_window, self.fit_legacy_gl_root,
            self.resize_flexible_views, self.stable_launch_art,
            self.ignore_gl_errors, self.zero_stack_after_guest_to_host_call,
            match self.gles1_implementation {
                Some(GLESImplementation::GLES1Native) => "native",
                Some(GLESImplementation::GLES1OnGL2) => "translated",
                None => "auto",
            },
            self.preferred_languages.is_some(),
            self.x_tilt_range, self.y_tilt_range, self.x_tilt_offset, self.y_tilt_offset,
            self.analog_stick_tilt_controls, self.deadzone, self.button_to_touch.len(),
            self.dpad_to_touch.is_some(), self.stick_to_touch.is_some(),
            self.stabilize_virtual_cursor.is_some(),
            if trials.is_empty() { "none" } else { trials.as_str() },
        )
    }

    /// Effective settings after defaults, user preferences and launch arguments.
    /// Exclude paths, identifiers and guest data.
    pub(crate) fn compatibility_summary(&self) -> String {
        format!(
            "layout={} moves={} texture_cap={} members={} weak_refs={} direct={} missing_text={} split={} detach={} pan={} pool=guarded network={}",
            self.test_mounted_layout, self.test_move_callbacks, self.trial_texture_limit,
            self.objc_cxx_members, self.weak_class_refs, self.direct_instances,
            self.compare_missing_string, self.test_mutable_split, self.test_wrapper_detach,
            self.test_button_pan, self.network_access,
        )
    }
}

#[test]
fn options_retired_261_flags_accept_saved_entries_without_reenabling_trials() {
    let mut opts = Options::default();
    let compatibility = opts.compatibility_summary();
    let resolved = opts.resolved_summary();
    for name in [
        "--test-array-file", "--test-atlas-rows", "--test-view-image-rows", "--test-nil-date",
        "--test-nil-scanner", "--test-layer-color", "--test-launch-views", "--test-pool-reuse",
    ] {
        assert_eq!(opts.parse_argument(name), Ok(true));
    }
    assert_eq!(opts.compatibility_summary(), compatibility);
    assert_eq!(opts.resolved_summary(), resolved);
    assert_eq!(opts.parse_argument("--test-launch-views-unknown"), Ok(false));
}

#[test]
fn phase66_launch_overrides_are_visible_without_logging_language_contents() {
    let mut opts = Options::default();
    assert!(opts.resolved_summary().contains("gl_ignore=false clear_stack=None renderer_request=auto locale_override=false tilt=60,60,0,0 controls=true,0.1,0,false,false,false "));
    opts.ignore_gl_errors = true;
    opts.zero_stack_after_guest_to_host_call = Some(25);
    opts.gles1_implementation = Some(GLESImplementation::GLES1OnGL2);
    opts.preferred_languages = Some(vec!["private-value".into()]);
    opts.y_tilt_offset = 24.;
    opts.stick_to_touch = Some((1., 2., 3., 4.));
    let text = opts.resolved_summary();
    assert!(text.contains("gl_ignore=true clear_stack=Some(25) renderer_request=translated locale_override=true tilt=60,60,0,24 controls=true,0.1,0,false,true,false "));
    assert!(!text.contains("private-value"));
    opts.gles1_implementation = Some(GLESImplementation::GLES1Native);
    assert!(opts.resolved_summary().contains("renderer_request=native "));
}

#[test]
fn phase59_shared_launch_defaults_are_observable() {
    let mut opts = Options::default();
    assert_eq!(opts.compatibility_summary(), "layout=true moves=true texture_cap=true members=true weak_refs=true direct=true missing_text=true split=false detach=false pan=true pool=guarded network=false");
    let resolved = opts.resolved_summary();
    assert!(resolved.contains("defaults=rfq-10b500-old-linked-v1 social=baseline fps=Some(60.0)"));
    assert!(resolved.ends_with("desktop_trials=none"));
    opts.user_defaults_compatibility_profile = UserDefaultsCompatibilityProfile::Baseline;
    opts.fps_limit = None;
    assert!(opts.resolved_summary().contains("defaults=baseline social=baseline fps=None"));
    #[cfg(windows)]
    {
        opts.test_palette = true;
        opts.test_resource_cwd = true;
        assert!(opts.resolved_summary().ends_with("desktop_trials=test_palette,test_resource_cwd"));
    }
    opts.test_mounted_layout = false;
    opts.test_button_pan = false;
    let current = opts.compatibility_summary();
    assert!(current.starts_with("layout=false moves=true "));
    assert!(current.contains("detach=false pan=false pool=guarded"));
}

impl Default for Options {
    fn default() -> Self {
        Options {
            fullscreen: false,
            device_family: None,
            initial_orientation: DeviceOrientation::Portrait,
            align_controller_orientation: false,
            layout_swapped_drawable: true,
            keep_launch_landscape: true,
            rotate_indexed_window: true,
            fit_legacy_gl_root: true,
            resize_flexible_views: true,
            objc_cxx_members: true,
            weak_class_refs: true,
            direct_instances: true,
            stable_launch_art: false,
            navigation_back_control: true,
            compare_missing_string: true,
            test_mutable_split: false,
            test_es2: true,
            native_es2: true,
            #[cfg(windows)]
            test_palette: false,
            test_wrapper_detach: false,
            test_mounted_layout: true,
            test_move_callbacks: true,
            #[cfg(windows)]
            test_nav_art: false,
            test_button_pan: true,
            #[cfg(windows)]
            test_zero_width: false,
            #[cfg(windows)]
            test_bundle_cache: false,
            #[cfg(windows)]
            test_text_inset: false,
            #[cfg(windows)]
            test_omit_controller: false,
            #[cfg(windows)]
            test_nil_plist: false,
            #[cfg(windows)]
            test_embedded_load: false,
            #[cfg(windows)]
            test_web_policy: false,
            #[cfg(windows)]
            test_resource_cwd: false,
            #[cfg(windows)]
            test_unpaired_view_commit: false,
            #[cfg(windows)]
            test_clear_on_alloc: false,
            #[cfg(windows)]
            layout_visible_window: false,
            #[cfg(windows)]
            launch_rotation_events: false,
            trial_texture_limit: true,
            limited_npot: true,
            preserve_controller_geometry: false,
            scale_hack: NonZeroU32::new(1).unwrap(),
            analog_stick_tilt_controls: true,
            deadzone: 0.1,
            x_tilt_range: 60.0,
            y_tilt_range: 60.0,
            x_tilt_offset: 0.0,
            y_tilt_offset: 0.0,
            button_to_touch: HashMap::new(),
            dpad_to_touch: None,
            stick_to_touch: None,
            stabilize_virtual_cursor: None,
            gles1_implementation: None,
            direct_memory_access: true,
            gdb_listen_addrs: None,
            preferred_languages: None,
            headless: false,
            print_fps: false,
            display_self_test: false,
            display_trace: false,
            fps_limit: Some(60.0), // Original iPhone is 60Hz and uses v-sync,
            force_composition: false,
            network_access: false,
            popup_errors: true,
            dumping_options: Default::default(),
            dumping_file: crate::paths::user_data_base_path().join("DUMP.txt"),
            ignore_gl_errors: false,
            zero_stack_after_guest_to_host_call: None,
            // Consolidated Development keeps diagnostic capability available
            // but does not record an ordinary launch unless explicitly enabled.
            diagnostics: false,
            explicit_flight_recorder: false,
            diagnostic_campaign: DiagnosticCampaign::Off,
            diagnostic_watch_addresses: Vec::new(),
            // NSUserDefaults remains an ordinary shared contract. Guest
            // OpenFeint loading is intentionally separate and opt-in; no
            // bundle identity activates it.
            user_defaults_compatibility_profile:
                UserDefaultsCompatibilityProfile::Rfq10B500OldLinkedV1,
            openfeint_compatibility_profile: OpenFeintCompatibilityProfile::Baseline,
        }
    }
}

impl Options {
    /// Parse the command-line argument syntax for an option. Returns `Ok(true)`
    /// if the option was valid and has been applied, or `Ok(false)` if the
    /// option was not recognized.
    pub fn parse_argument(&mut self, arg: &str) -> Result<bool, String> {
        fn parse_degrees(arg: &str, name: &str) -> Result<f32, String> {
            let arg: f32 = arg
                .parse()
                .map_err(|_| format!("Value for {name} is invalid"))?;
            if !arg.is_finite() || !(-360.0..=360.0).contains(&arg) {
                return Err(format!("Value for {name} is out of range"));
            }
            Ok(arg)
        }

        if arg == "--navigation-back-control" {
            self.navigation_back_control = true;
            return Ok(true);
        }
        if arg == "--stable-launch-art" {
            self.stable_launch_art = true;
            return Ok(true);
        }
        #[cfg(any(windows, test))]
        if arg == "--test-legacy-texture-profile" {
            self.limited_npot = false;
            return Ok(true);
        }
        #[cfg(any(windows, test))]
        if arg == "--test-strict-direct-instances" {
            self.direct_instances = false;
            return Ok(true);
        }
        if arg == "--direct-instances" {
            self.direct_instances = true;
            return Ok(true);
        }
        #[cfg(any(windows, test))]
        if arg == "--test-strict-class-refs" {
            self.weak_class_refs = false;
            return Ok(true);
        }
        if arg == "--weak-class-refs" {
            self.weak_class_refs = true;
            return Ok(true);
        }
        if arg == "--fit-legacy-gl-root" {
            self.fit_legacy_gl_root = true;
            echo!("Display experiment enabled: full height at startup");
            return Ok(true);
        }
        if arg == "--resize-flexible-views" {
            self.resize_flexible_views = true;
            return Ok(true);
        }
        if arg == "--objc-cxx-members" {
            self.objc_cxx_members = true;
            return Ok(true);
        }
        if arg == "--rotate-indexed-window" {
            self.rotate_indexed_window = true;
            return Ok(true);
        }
        if arg == "--keep-launch-landscape" {
            self.keep_launch_landscape = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-clear-on-alloc" {
            self.test_clear_on_alloc = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-unpaired-view-commit" {
            self.test_unpaired_view_commit = true;
            return Ok(true);
        }
        if arg == "--test-mutable-split" {
            self.test_mutable_split = true;
            return Ok(true);
        }
        if arg == "--test-wrapper-detach" {
            self.test_wrapper_detach = true;
            return Ok(true);
        }
        if arg == "--test-mounted-layout" {
            self.test_mounted_layout = true;
            return Ok(true);
        }
        // Both hosts accept saved 2.61 opt-ins after the corresponding
        // behavior becomes standard. Unknown names still fail validation.
        if matches!(
            arg,
            "--test-atlas-rows"
                | "--test-view-image-rows"
                | "--test-array-file"
                | "--test-nil-scanner"
                | "--test-nil-date"
                | "--test-layer-color"
                | "--test-launch-views"
                | "--test-pool-reuse"
        ) {
            return Ok(true);
        }
        if arg == "--test-move-callbacks" {
            self.test_move_callbacks = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-nav-art" {
            self.test_nav_art = true;
            return Ok(true);
        }
        if arg == "--test-button-pan" {
            self.test_button_pan = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-zero-width" {
            self.test_zero_width = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-bundle-cache" {
            self.test_bundle_cache = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-text-inset" {
            self.test_text_inset = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-omit-controller" {
            self.test_omit_controller = true;
            return Ok(true);
        }
        if arg == "--disable-opengl-es2" {
            self.test_es2 = false;
            self.native_es2 = false;
            return Ok(true);
        }
        if arg == "--test-native-es2" {
            self.test_es2 = true;
            self.native_es2 = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-es1-only" {
            // Windows regression comparison only. Never exposed in phone settings.
            self.test_es2 = false;
            self.native_es2 = false;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-es2" {
            self.test_es2 = true;
            self.native_es2 = false;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-palette" {
            self.test_palette = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-resource-cwd" {
            self.test_resource_cwd = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-web-policy" {
            self.test_web_policy = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-nil-plist" {
            self.test_nil_plist = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-embedded-load" {
            self.test_embedded_load = true;
            return Ok(true);
        }
        if arg == "--compare-missing-string" {
            self.compare_missing_string = true;
            return Ok(true);
        }
        if arg == "--layout-swapped-drawable" {
            self.layout_swapped_drawable = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--layout-visible-window" {
            self.layout_visible_window = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--launch-rotation-events" {
            if self.preserve_controller_geometry {
                return Err("Launch rotation events require controller geometry updates".into());
            }
            self.launch_rotation_events = true;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--test-host-texture-limit" {
            self.trial_texture_limit = false;
            return Ok(true);
        }
        #[cfg(windows)]
        if arg == "--trial-texture-limit" {
            self.trial_texture_limit = true;
            return Ok(true);
        }
        if arg == "--fullscreen" {
            self.fullscreen = true;
        } else if arg == "--upside-down" {
            self.initial_orientation = DeviceOrientation::PortraitUpsideDown;
        } else if arg == "--align-controller-orientation" {
            self.align_controller_orientation = true;
        } else if arg == "--limited-npot" {
            self.limited_npot = true;
        } else if arg == "--preserve-controller-geometry" {
            #[cfg(windows)]
            if self.launch_rotation_events {
                return Err("Launch rotation events require controller geometry updates".into());
            }
            self.preserve_controller_geometry = true;
        } else if arg == "--landscape-left" {
            self.initial_orientation = DeviceOrientation::LandscapeLeft;
        } else if arg == "--landscape-right" {
            self.initial_orientation = DeviceOrientation::LandscapeRight;
        } else if let Some(value) = arg.strip_prefix("--device-family=") {
            let parsed =
                DeviceFamily::try_from(value).map_err(|_| "Invalid device family".to_string())?;
            self.device_family = Some(parsed);
        } else if let Some(value) = arg.strip_prefix("--scale-hack=") {
            self.scale_hack = value
                .parse()
                .map_err(|_| "Invalid scale hack factor".to_string())?;
        } else if arg == "--disable-analog-stick-tilt-controls" {
            self.analog_stick_tilt_controls = false;
        } else if let Some(value) = arg.strip_prefix("--deadzone=") {
            self.deadzone = parse_degrees(value, "deadzone")?;
        } else if let Some(value) = arg.strip_prefix("--x-tilt-range=") {
            self.x_tilt_range = parse_degrees(value, "X tilt range")?;
        } else if let Some(value) = arg.strip_prefix("--y-tilt-range=") {
            self.y_tilt_range = parse_degrees(value, "Y tilt range")?;
        } else if let Some(value) = arg.strip_prefix("--x-tilt-offset=") {
            self.x_tilt_offset = parse_degrees(value, "X tilt offset")?;
        } else if let Some(value) = arg.strip_prefix("--y-tilt-offset=") {
            self.y_tilt_offset = parse_degrees(value, "Y tilt offset")?;
        } else if let Some(values) = arg.strip_prefix("--button-to-touch=") {
            let (button, coords) = values
                .split_once(',')
                .ok_or_else(|| "--button-to-touch= requires three values".to_string())?;
            let (x, y) = coords
                .split_once(',')
                .ok_or_else(|| "--button-to-touch= requires three values".to_string())?;
            let button = match button {
                "DPadLeft" => Ok(Button::DPadLeft),
                "DPadUp" => Ok(Button::DPadUp),
                "DPadRight" => Ok(Button::DPadRight),
                "DPadDown" => Ok(Button::DPadDown),
                "Start" => Ok(Button::Start),
                "A" => Ok(Button::A),
                "B" => Ok(Button::B),
                "X" => Ok(Button::X),
                "Y" => Ok(Button::Y),
                "LeftShoulder" => Ok(Button::LeftShoulder),
                _ => Err("Invalid button for --button-to-touch=".to_string()),
            }?;
            let x: f32 = x
                .parse()
                .map_err(|_| "Invalid X co-ordinate for --button-to-touch=".to_string())?;
            let y: f32 = y
                .parse()
                .map_err(|_| "Invalid Y co-ordinate for --button-to-touch=".to_string())?;
            self.button_to_touch.insert(button, (x, y));
        } else if let Some(values) = arg.strip_prefix("--stick-to-touch=") {
            let nums: [f32; 4] = values
                .split(',')
                .map(|s| s.parse::<f32>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "invalid --stick-to-touch".to_string())?
                .try_into()
                .map_err(|_| "--stick-to-touch= requires four values".to_string())?;

            self.stick_to_touch = Some((nums[0], nums[1], nums[2], nums[3]));
        } else if let Some(values) = arg.strip_prefix("--dpad-to-touch=") {
            let nums: [f32; 4] = values
                .split(',')
                .map(|s| s.parse::<f32>())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "invalid --dpad-to-touch".to_string())?
                .try_into()
                .map_err(|_| "--dpad-to-touch= requires four values".to_string())?;

            self.dpad_to_touch = Some((nums[0], nums[1], nums[2], nums[3]));
        } else if let Some(value) = arg.strip_prefix("--stabilize-virtual-cursor=") {
            let (smoothing_strength, sticky_radius) = value
                .split_once(',')
                .ok_or_else(|| "--stabilize-virtual-cursor= requires two values".to_string())?;
            let smoothing_strength: f32 = smoothing_strength
                .parse()
                .ok()
                .filter(|&s| s >= 0.0)
                .ok_or_else(|| {
                    "Invalid smoothing strength for --stabilize-virtual-cursor=".to_string()
                })?;
            let sticky_radius: f32 = sticky_radius
                .parse()
                .ok()
                .filter(|&s| s >= 0.0)
                .ok_or_else(|| {
                    "Invalid sticky radius for --stabilize-virtual-cursor=".to_string()
                })?;
            self.stabilize_virtual_cursor = Some((smoothing_strength, sticky_radius));
        } else if let Some(value) = arg.strip_prefix("--gles1=") {
            self.gles1_implementation = Some(
                GLESImplementation::from_short_name(value)
                    .map_err(|_| "Unrecognized --gles1= value".to_string())?,
            );
        } else if arg == "--disable-direct-memory-access" {
            self.direct_memory_access = false;
        } else if let Some(value) = arg.strip_prefix("--diagnostics=") {
            self.explicit_flight_recorder = match value {
                "off" => false,
                "flight" => true,
                _ => return Err("Expected --diagnostics=off or --diagnostics=flight".into()),
            };
            self.diagnostics = self.explicit_flight_recorder || self.diagnostic_campaign.is_enabled();
        } else if let Some(value) = arg.strip_prefix("--diagnostic-campaign=") {
            self.diagnostic_campaign = match value {
                "off" => DiagnosticCampaign::Off,
                "level3-provenance" => DiagnosticCampaign::Level3Provenance,
                "swordigo-uidocument" => DiagnosticCampaign::SwordigoUIDocument,
                _ => return Err(
                    "Expected --diagnostic-campaign=off, level3-provenance, or swordigo-uidocument"
                        .into(),
                ),
            };
            self.diagnostics = self.explicit_flight_recorder || self.diagnostic_campaign.is_enabled();
        } else if let Some(value) = arg.strip_prefix("--diagnostic-watch-addresses=") {
            let addresses = value
                .split(',')
                .take(9)
                .map(|value| {
                    u32::from_str_radix(value.strip_prefix("0x").unwrap_or(value), 16).map_err(
                        |_| "Expected comma-separated hexadecimal guest addresses".to_string(),
                    )
                })
                .collect::<Result<Vec<_>, _>>()?;
            if addresses.is_empty() || addresses.len() > 8 || addresses.contains(&0) {
                return Err("Expected one to eight nonzero diagnostic addresses".into());
            }
            self.diagnostic_watch_addresses = addresses;
        } else if let Some(value) = arg.strip_prefix("--ns-user-defaults-profile=") {
            self.user_defaults_compatibility_profile =
                match value {
                    "baseline" => UserDefaultsCompatibilityProfile::Baseline,
                    "rfq-10b500-old-linked-v1" => {
                        UserDefaultsCompatibilityProfile::Rfq10B500OldLinkedV1
                    }
                    _ => return Err(
                        "Expected --ns-user-defaults-profile=baseline or rfq-10b500-old-linked-v1"
                            .into(),
                    ),
                };
        } else if let Some(value) = arg.strip_prefix("--openfeint-profile=") {
            self.openfeint_compatibility_profile = match value {
                "baseline" => OpenFeintCompatibilityProfile::Baseline,
                "guest-local-init-v1" => OpenFeintCompatibilityProfile::GuestLocalInitV1,
                _ => {
                    return Err(
                        "Expected --openfeint-profile=baseline or guest-local-init-v1".into(),
                    )
                }
            };
        } else if let Some(address) = arg.strip_prefix("--gdb=") {
            let addrs = address
                .to_socket_addrs()
                .map_err(|e| format!("Could not resolve GDB server listen address: {e}"))?
                .collect();
            self.gdb_listen_addrs = Some(addrs);
        } else if let Some(value) = arg.strip_prefix("--preferred-languages=") {
            self.preferred_languages = Some(value.split(',').map(ToOwned::to_owned).collect());
        } else if arg == "--headless" {
            self.headless = true;
            // Can't show the dialog box when headless!
            self.popup_errors = false;
        } else if arg == "--display-self-test" {
            self.display_self_test = true;
        } else if arg == "--display-trace" {
            self.display_trace = true;
        } else if arg == "--print-fps" {
            self.print_fps = true;
        } else if let Some(value) = arg.strip_prefix("--fps-limit=") {
            if value == "off" {
                self.fps_limit = None;
            } else {
                let limit: f64 = value
                    .parse()
                    .ok()
                    .filter(|&v| v > 0.0)
                    .ok_or_else(|| "Invalid value for --fps-limit=".to_string())?;
                self.fps_limit = Some(limit);
            }
        } else if arg == "--force-composition" {
            self.force_composition = true;
        } else if arg == "--allow-network-access" {
            self.network_access = true;
        } else if arg == "--no-error-popup" {
            self.popup_errors = false;
        } else if let Some(values) = arg.strip_prefix("--dump=") {
            self.dumping_options = parse_dump_options(values)?;
        } else if let Some(path) = arg.strip_prefix("--dump-file=") {
            self.dumping_file = crate::paths::user_data_base_path().join(path);
        } else if arg == "--ignore-gl-errors" {
            self.ignore_gl_errors = true;
        } else if let Some(value) = arg.strip_prefix("--zero-stack-after-guest-to-host-call=") {
            self.zero_stack_after_guest_to_host_call = Some(value.parse().map_err(|_| {
                "Invalid value for --zero-stack-after-guest-to-host-call=".to_string()
            })?);
        } else {
            return Ok(false);
        };
        Ok(true)
    }
}

/// Try to get app-specific options from a file.
///
/// Returns [Ok] if there is no error when reading the file, otherwise [Err].
/// The [Ok] value is a [Some] with the options if they could be found, or
/// [None] if no options were found for this app.
pub fn get_options_from_file<F: Read>(file: F, app_id: &str) -> Result<Option<String>, String> {
    let file = BufReader::new(file);
    for (line_no, line) in BufRead::lines(file).enumerate() {
        // Line numbering usually starts from 1
        let line_no = line_no + 1;

        let line = line.map_err(|e| format!("Error while reading line {line_no}: {e}"))?;

        // # for single-line comments
        let line = if let Some((rest, _)) = line.split_once('#') {
            rest
        } else {
            &line
        };

        // Empty/all-comment lines ignored
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let (line_app_id, line_options) = line.split_once(':').ok_or_else(|| format!("Line {line_no} is not a comment and is missing a colon (:) to separate the app ID from the options"))?;
        let line_app_id = line_app_id.trim();

        if line_app_id != app_id {
            continue;
        }

        let line_options = line_options.trim();
        if line_options.is_empty() {
            return Ok(None);
        } else {
            return Ok(Some(line_options.to_string()));
        }
    }
    Ok(None)
}

#[derive(Default, Clone)]
pub struct DumpingOptions {
    pub linking_info: bool,
    pub symbols: bool,
}

impl DumpingOptions {
    /// Check if any of the dumping options are active.
    pub fn any(&self) -> bool {
        self.linking_info || self.symbols
    }
}

#[cfg(all(test, windows))]
#[test]
fn phase14_comparison_modes_are_opt_in_and_reject_suppressed_callbacks() {
    let defaults = Options::default();
    assert!(!defaults.align_controller_orientation && !defaults.preserve_controller_geometry);
    assert!(defaults.limited_npot && !defaults.layout_visible_window && !defaults.launch_rotation_events);
    let keep = "--preserve-controller-geometry";
    let rotate = "--launch-rotation-events";
    for (a, b) in [(keep, rotate), (rotate, keep)] {
        let mut options = Options::default();
        assert_eq!(options.parse_argument(a), Ok(true));
        assert!(options.parse_argument(b).is_err());
        assert_eq!(options.preserve_controller_geometry, a == keep);
        assert_eq!(options.launch_rotation_events, a == rotate);
    }
}

fn parse_dump_options(options: &str) -> Result<DumpingOptions, String> {
    let mut dumping_options = DumpingOptions::default();
    for opt in options.split(",") {
        if opt == "linking-info" {
            // Dumps linked symbols, classes and selectors for the given app
            dumping_options.linking_info = true;
        } else if opt == "symbols" {
            // Dumps touchHLE provided symbols and exits
            dumping_options.symbols = true;
        } else {
            return Err(format!("Unrecognized option {opt} for --dump=..."));
        }
    }
    Ok(dumping_options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_es2_is_the_shared_default() {
        let opts = Options::default();
        assert!(opts.test_es2 && opts.native_es2);
        assert!(opts.resolved_summary().contains(" es2=native "));
        #[cfg(windows)]
        {
            let mut opts = opts;
            for (arg, enabled, native) in [
                ("--test-es2", true, false),
                ("--test-es1-only", false, false),
                ("--test-native-es2", true, true),
            ] {
                assert_eq!(opts.parse_argument(arg), Ok(true));
                assert_eq!((opts.test_es2, opts.native_es2), (enabled, native));
            }
        }
    }

    #[test]
    fn options_diagnostic_levels_reset_independently_of_explicit_recording() {
        let mut opts = Options::default();
        assert_eq!(opts.parse_argument("--diagnostic-watch-addresses=0x1230"), Ok(true));
        assert!(opts.active_write_watches().is_empty());
        for requested in [false, true] {
            let flight = if requested { "--diagnostics=flight" } else { "--diagnostics=off" };
            assert_eq!(opts.parse_argument(flight), Ok(true));
            assert_eq!(opts.parse_argument("--diagnostic-campaign=level3-provenance"), Ok(true));
            assert!(opts.diagnostics);
            assert_eq!(opts.active_write_watches(), &[0x1230]);
            assert_eq!(opts.parse_argument("--diagnostic-campaign=off"), Ok(true));
            assert_eq!(opts.diagnostics, requested);
            assert_eq!(opts.active_write_watches().len(), usize::from(requested));
        }
        assert_eq!(opts.parse_argument("--diagnostics=off"), Ok(true));
        assert!(opts.active_write_watches().is_empty());
        assert!(opts.resolved_summary().contains("diagnostics=false memory=true"));
    }

    #[test]
    fn options_shipped_defaults_never_select_diagnostic_games() {
        for line in include_str!("../touchHLE_default_options.txt").lines() {
            let body = line.split('#').next().unwrap().trim();
            if body.is_empty() { continue; }
            let (_, args) = body.split_once(':').unwrap();
            assert!(!args.contains("--diagnostic"));
            let mut opts = Options::default();
            for arg in args.split_ascii_whitespace() {
                assert_eq!(opts.parse_argument(arg), Ok(true), "{arg}");
            }
            assert!(!opts.diagnostics && opts.active_write_watches().is_empty());
        }
    }

    #[test]
    fn recorder_defaults_off_but_allows_explicit_override() {
        let mut options = Options::default();
        assert!(!options.diagnostics);
        assert_eq!(options.diagnostic_campaign, DiagnosticCampaign::Off);
        assert_eq!(options.parse_argument("--diagnostics=off"), Ok(true));
        assert!(!options.diagnostics);
        assert_eq!(options.parse_argument("--diagnostics=flight"), Ok(true));
        assert!(options.diagnostics);
        assert!(options.parse_argument("--diagnostics=unknown").is_err());
        assert!(options
            .parse_argument("--diagnostic-watch-addresses=0x1230,4560")
            .is_ok());
        assert_eq!(options.diagnostic_watch_addresses, [0x1230, 0x4560]);
        for invalid in ["", "0", "xyz", "1,2,3,4,5,6,7,8,9"] {
            assert!(options
                .parse_argument(&format!("--diagnostic-watch-addresses={invalid}"))
                .is_err());
        }
        assert_eq!(options.diagnostic_watch_addresses, [0x1230, 0x4560]);
        assert_eq!(options.diagnostic_campaign, DiagnosticCampaign::Off);
        assert_eq!(
            options.parse_argument("--diagnostic-campaign=level3-provenance"),
            Ok(true)
        );
        assert_eq!(
            options.diagnostic_campaign,
            DiagnosticCampaign::Level3Provenance
        );
        assert!(options.diagnostics);
        assert_eq!(
            options.parse_argument("--diagnostic-campaign=swordigo-uidocument"),
            Ok(true)
        );
        assert!(options.diagnostic_campaign.is_intervention());
        assert!(options
            .parse_argument("--diagnostic-campaign=not-a-campaign")
            .is_err());
    }

    #[test]
    fn user_defaults_shared_contract_is_default_with_explicit_rollback() {
        let mut options = Options::default();
        assert_eq!(
            options.user_defaults_compatibility_profile,
            UserDefaultsCompatibilityProfile::Rfq10B500OldLinkedV1
        );
        assert!(options
            .user_defaults_compatibility_profile
            .rfq_snapshot_and_mutable_reload());

        assert_eq!(
            options.parse_argument("--ns-user-defaults-profile=rfq-10b500-old-linked-v1"),
            Ok(true)
        );
        assert_eq!(
            options.user_defaults_compatibility_profile,
            UserDefaultsCompatibilityProfile::Rfq10B500OldLinkedV1
        );
        assert_eq!(
            options.user_defaults_compatibility_profile.as_str(),
            "rfq-10b500-old-linked-v1"
        );

        assert!(options
            .parse_argument("--ns-user-defaults-profile=not-a-profile")
            .is_err());
        assert_eq!(
            options.user_defaults_compatibility_profile,
            UserDefaultsCompatibilityProfile::Rfq10B500OldLinkedV1
        );
        assert_eq!(
            options.parse_argument("--ns-user-defaults-profile=baseline"),
            Ok(true)
        );
        assert_eq!(
            options.user_defaults_compatibility_profile,
            UserDefaultsCompatibilityProfile::Baseline
        );

        let unrelated_app = Options::default();
        assert_eq!(
            unrelated_app.user_defaults_compatibility_profile,
            UserDefaultsCompatibilityProfile::Rfq10B500OldLinkedV1
        );
    }

    #[test]
    fn openfeint_baseline_is_default_and_guest_contract_is_explicit() {
        let mut options = Options::default();
        assert_eq!(
            options.openfeint_compatibility_profile,
            OpenFeintCompatibilityProfile::Baseline
        );
        assert_eq!(options.openfeint_compatibility_profile.as_str(), "baseline");
        assert!(!options.openfeint_compatibility_profile.guest_local_init());

        assert_eq!(
            options.parse_argument("--openfeint-profile=guest-local-init-v1"),
            Ok(true)
        );
        assert_eq!(
            options.openfeint_compatibility_profile.as_str(),
            "guest-local-init-v1"
        );
        assert!(options.openfeint_compatibility_profile.guest_local_init());

        assert!(options
            .parse_argument("--openfeint-profile=unknown")
            .is_err());
        assert_eq!(
            options.openfeint_compatibility_profile,
            OpenFeintCompatibilityProfile::GuestLocalInitV1
        );
        assert_eq!(
            options.parse_argument("--openfeint-profile=baseline"),
            Ok(true)
        );
        assert_eq!(
            options.openfeint_compatibility_profile,
            OpenFeintCompatibilityProfile::Baseline
        );
        assert!(!options.openfeint_compatibility_profile.guest_local_init());

        let unrelated_app = Options::default();
        assert_eq!(
            unrelated_app.openfeint_compatibility_profile,
            OpenFeintCompatibilityProfile::Baseline
        );
    }
}

#[cfg(test)]
#[test]
fn phase32_texture_default_requires_no_package_selection() {
    assert!(Options::default().trial_texture_limit);
}

#[cfg(all(windows,test))]
#[test]
fn phase32_texture_host_comparison_remains_available() {
    let mut opts = Options::default();
    assert_eq!(opts.parse_argument("--test-host-texture-limit"), Ok(true));
    assert!(!opts.trial_texture_limit);
}
