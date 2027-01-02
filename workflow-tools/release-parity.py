"""Check for known source omissions before packaging. Static triage, not platform qualification."""
from pathlib import Path
import subprocess,sys,re
repo=Path(__file__).resolve().parents[1]
import hashlib,re,subprocess,tarfile,io,collections
def host_review(ref):
    raw=subprocess.check_output(['git','-C',repo,'archive','--format=tar',ref,'src'])
    with tarfile.open(fileobj=io.BytesIO(raw)) as files:
        return boundaries({f.name:files.extractfile(f).read().decode('utf8') for f in files if f.isfile() and f.name.endswith('.rs')})
def boundaries(files):
    seen=collections.Counter()
    for path,s in sorted(files.items()):
        if path in ('src/phase1.rs','src/marks.rs','src/pilot_keys.rs') or path.startswith('src/phase1/'):
            seen[(path,'harness',hashlib.sha256(s.replace('\r\n', '\n').encode()).hexdigest())]+=1
            continue
        # Keep balanced multiline cfg expressions and the statement they guard.
        clean=' '.join(line.strip() for line in s.splitlines() if line.strip() and not line.strip().startswith('//'))
        for m in re.finditer(r'\bcfg(?:_attr|!)?\s*\(|\b(?:phase1|marks|pilot_keys)\s*::|\b(?:env!|option_env!)\s*\(',clean):
            start=m.start()
            end=m.end()
            expr=m[0]
            if expr.endswith('('):
                level=1
                while level and end<len(clean):
                    level+=(clean[end]=='(')-(clean[end]==')')
                    end+=1
                expr=clean[start:end]
                if expr=='cfg(test)':continue
            seen[(path,expr,clean[end:end+80])]+=1
    return seen
def signature(seen):
    return hashlib.sha256(repr(sorted(seen.items())).encode()).hexdigest()

REVIEWED_HOST_SIGNATURE='430299532380894e22c358e2d3ff0d67ffee8af5372a20b5852f4b5b7e29b8dc'
def read(ref,file):
    return subprocess.check_output(['git','-C',repo,'show',ref+':src/frameworks/foundation/ns_'+file+'.rs'],text=True)
def shared_first_layout(win,app):
    layout=win.partition('// A GL root can cache')[2].partition('let view_frame: CGRect')[0]
    event=app.partition('let notif_name = get_static_str(env, UIApplicationDidBecomeActiveNotification);')[2].partition('|| rotated_root')[0]
    return (all(t in layout for t in ['if is_root && !env.framework_state.uikit.ui_view.ui_window.first_game_present','needs_layout','CAEAGLLayer','if gl && mounted(env)','state.pending_gl_rotation = Some((this, view_controller));','view layoutIfNeeded'])
        and 'self.pending_gl_rotation.take().is_some_and' in win and 'self.key_window == Some(window)' in win
        and '|| rotated_root' in app and 'ui_window.take_launch_orientation();' in event
        and all(t not in layout+event for t in ('cfg','phase1::','env.options.test_')))

def launch_lifetime(window):
    swap=window.partition('pub fn swap_window(&mut self) {')[2].partition('\n    }')[0]
    game=window.partition('fn swap_game_frame(')[2].partition('\n    }')[0]
    art=window.partition('fn display_splash(')[2].partition('\n    }')[0]
    rotate=window.partition('pub fn rotate_device(')[2].partition('\n    }')[0]
    return (0<swap.find('self.swap_surface();')<swap.find('self.splash_image = None;')
        and 'self.startup_art = None;' in swap and 'self.swap_window();' in game
        and art.count('self.swap_surface();')==1 and 'self.swap_window();' not in art
        and 'self.splash_image = None;' not in art and 'if self.splash_image.is_some()' in rotate
        and 'self.display_splash();' in rotate and '#[cfg' not in swap)

def queued_samples(w,u,t):
    return ('sample_time(Instant::now(), ticks, event.get_timestamp())' in w
        and 'ticks.wrapping_sub(sample)' in w and '}, sampled))' in w
        and 'let sampled = queued.as_ref().map(|(_, time)| *time);' in u
        and 'ui_touch::handle_sample(env, event, sampled.unwrap_or_else(Instant::now))' in u
        and 'sampled.saturating_duration_since(env.startup_time)' in t
        and 'dispatch_sample(env, event, timestamp);' in t
        and all('handle_touches_'+phase+'(env, map, timestamp)' in t for phase in ['down','move','up'])
        and t.count('ui_event::new_event(env, all_touches, timestamp)')==3)

def graphics_lifetime(s):
    fields=s.partition('pub struct GLContext {')[2].partition('}')[0].split()
    factory=s.partition('pub fn create_gl_context(')[2].partition('pub fn gl_get_proc_address')[0]
    return (fields==['handle:', 'sdl2::video::GLContext,', '_window:', 'sdl2::video::Window,']
            and s.count('gl_create_context()')==1
            and 'let gl_ctx = self.window.gl_create_context()?;' in factory
            and 'Ok(GLContext{handle:gl_ctx,_window:self.window.clone(),})' in ''.join(factory.split()))

def motion_schedule(s):
    d=s.partition('setDelegate:(id)delegate {')[2].partition('\n}')[0]
    first=s.partition('fn handle_accelerometer(')[2].partition('let pool:')[0]
    sent=s.partition('if responds {')[2].partition('#[cfg(windows)]')[0]
    return ('let next = (delegate != nil).then_some(delegate);' in d
        and 0 < d.find('if state.delegate != next {') < d.find('state.due_by = None;') < d.find('state.delegate = next;')
        and '#[cfg' not in d and 'let delegate = state.delegate?;' in first
        and 'let new_due_by = now.checked_add(rust_interval)' in first
        and 'return Some(new_due_by);' in first
        and 0 < sent.find('didAccelerate:acceleration]') < sent.find('summary.returned =')
        and 'motion-input samples=' in s and 'motion-delivery callbacks_returned=' in sent
        and 'summary.observe([x, y, z])' in s and 'if self.count >= 1024' in s)

def guarded_parse(r):
    call=r.partition('propertyListFromData:(id)data')[2].partition('\n}')[0]
    helper=r.partition('pub(crate) fn parse_owned(')[2].partition('\n}')[0]
    return ('let result = parse_owned(env, data, opt, format, error_string);' in call
            and 'ns_data::' not in call and '#[cfg' not in call+helper
            and helper.count('ns_data::to_rust_slice')==1
            and 'if data != nil && opt <= NSPropertyListMutableContainersAndLeaves {\n        let slice = ns_data::to_rust_slice(env, data);' in helper
            and helper.rstrip().endswith('\n    nil'))

def default_es2(options,picker):
    choice=picker.partition('label: "OpenGL ES 2",')[2].partition('QuickOption {')[0]
    return all(x in choice for x in ('default: true,','desktop_only: false,','off: Some("--disable-opengl-es2")','on: None,')) and all(x in options for x in ('native_es2: true,','test_es2: true,','if arg == "--disable-opengl-es2" {\n            self.test_es2 = false;\n            self.native_es2 = false;'))

def audit(ref):
    r=read(ref,'property_list_serialization')
    start=r.index('propertyListFromData:(id)data')
    checks={'Missing property list returns failure before data borrow':guarded_parse(r),
      'Property list write validates graph': 'validate_property_list_graph(' in r[r.index('dataFromPropertyList:(id)'):start]}
    for cls in ('array','dictionary'):
        s=read(ref,cls)
        for label,path in [('file','GuestPath::new(&path)'),('URL','&path')]:
            key=f'Mutable {cls} nested containers via {label}'
            test='true' if cls=='array' else 'false'
            checks[key]=bool(re.search(r'deserialize_plist_from_file_with_mutability\(\s*env,\s*'+re.escape(path)+r',\s*'+test+r',\s*plist::NSPropertyListMutableContainers',s)) and 'if env.options.test_array_file' not in s
    def source(path):
        return subprocess.check_output(['git','-C',repo,'show',ref+':src/'+path+'.rs'],encoding='utf8')
    checks['Launch artwork expires after direct or composited presentation']=(launch_lifetime(source('window'))
        and 'swap_game_frame(true)' in source('frameworks/opengles/eagl')
        and 'swap_game_frame(false)' in source('frameworks/core_animation/composition'))
    win=source('frameworks/uikit/ui_view/ui_window')
    turn=win.partition('fn reversed_launch_turn(')[2].partition('fn restore_self_rotation(')[0]
    checks['Initial landscape reversal follows the owned drawable']=(
        'super::ui_view::ui_window::reconcile_launch_drawable(env, prev_orientation, current);' in source('frameworks/uikit/ui_application')
        and 'launch_quarter_turn = Some(transform)' in win and 'launch_quarter_turn = None' in source('frameworks/uikit/ui_view')
        and 'cfg(' not in turn and all(x in turn for x in ('state.first_game_present || state.launch_layout_closed','installed == Some(actual)','rotated_wrapper_matches','view setTransform:turn','phase28_launch_reversal_preserves_custom_and_unowned_transforms')))

    launch=win.partition('// A legacy nib')[2].partition('let current_orientation')[0]
    checks['Initial swapped GL surface shared before first presentation']=all(x in launch for x in ['initial_landscape_pair','first_game_present','[false, false, true, true]','CAEAGLLayer']) and 'cfg' not in launch and 'fn initial_gl_requires_exact_swap' in win
    checks['Late rotation recorded, consumed and cleared across hosts']=all(t in body for body,t in [(source('frameworks/uikit/ui_application'),'state.late_rotation = Some(current)'),(win,'state.late_rotation.take()'),(source('frameworks/opengles/eagl'),'ui_window.late_rotation = None')]) and 'cfg' not in win.partition('// Check the first game view')[2].partition('let pending')[0]
    checks['Shared Boolean type distinguishes numeric zero and one']='export_c_func!(CFBooleanGetTypeID())' in source('frameworks/core_foundation/cf_number') and 'ns_value::is_cf_boolean(env, object)' in source('frameworks/core_foundation/cf_type') and 'boolean_cache.contains(&Some(object))' in source('frameworks/foundation/ns_value')
    checks['Shared stderr category across all three writers']=all('observe_guest_stderr(' in source(f) for f in ['libc/stdio','libc/stdio/printf','libc/posix_io'])
    checks['Registered interface comparison']='fn development_windows_registered_interfaces()' in source('dyld')
    checks['Shared string lookup scoped to requested library']='Dyld::lookup_string_export' in source('libc/dlfcn') and 'Self::string_slot(env, key, value)' in source('dyld') and 'fn development_dlsym_string_slot_and_scope()' in source('libc/dlfcn')
    checks['Runtime method ownership check']='fn development_windows_method_ownership()' in source('dyld')
    sec=source('frameworks/security/sec_item').partition('pub const CONSTANTS:')[2].partition('];')[0]
    checks['Six security constants from Windows are present in the registered table']='sec_item::CONSTANTS' in source('frameworks/security') and all('"_kSec'+v+'"' in sec for v in ['AttrApplicationTag','AttrDescription','AttrKeyType','AttrKeyTypeRSA','ReturnPersistentRef','ReturnRef'])
    checks['Invalid ASCII returns failure']= 'fn ascii_rejects_high_bytes' in source('frameworks/foundation/ns_string') and 'if !bytes.is_ascii()' in source('frameworks/foundation/ns_string')
    checks['Shared initial GL layout and activation notification']=shared_first_layout(win,source('frameworks/uikit/ui_application'))
    wrapper=win.partition('// During initial controller rotation')[2].partition('// A GL root can cache')[0]
    checks['Single full-screen child follows initial rotation on both hosts']=all(x in wrapper for x in ['rotated_wrapper_matches','surface.autoresizing_mask == 0','child setFrame:frame']) and 'cfg' not in wrapper
    wrapper_view=source('frameworks/uikit/ui_view')
    checks['Unload empty fullscreen wrapper above GL without trial']=('|| super::ui_view::covers_window_drawable(env, parent, old_view)' in source('frameworks/uikit/ui_view_controller') and 'fn empty_wrapper_unload_only_exposes_matching_drawable_below' in wrapper_view and 'window.subviews[..index]' in wrapper_view)
    control=source('frameworks/uikit/ui_view/ui_control')
    checks['Default scrolling over eligible buttons and cancellation']=('test_button_pan: true,' in source('options') and 'eligible && enabled && can_cancel && delays' in control and 'end_button_pan(env, this, touches, event, true)' in control and 'phase28_button_cancel_releases_scroll' in source('frameworks/uikit/ui_touch'))
    cg=source('frameworks/core_graphics/cg_context')
    width=cg.partition('fn CGContextSetLineWidth(')[2].partition('fn CGContextSetStrokeColorWithColor')[0]
    checks['Zero stroke width preserves positive width on both hosts']=0<width.find('if width == 0.0 {')<width.find('return;')<width.find('assert!(width > 0.0)') and not any(x in width for x in ('cfg(', 'automated()', 'test_zero_width')) and 'CGContextSetLineWidth(env, ctx, 0.0);' in cg
    nsb=source('frameworks/foundation/ns_bundle')
    checks['Packaged bundles share bounded lifetime on both hosts']=all(x in nsb for x in ['relative.ends_with(".bundle")','if recent.len() > 12','packaged_bundle_identity_is_bounded_and_excludes_ordinary_directories']) and 'test_bundle_cache' not in nsb
    ur=source('frameworks/core_foundation/cf_url')
    opts=source('options')
    nil_order=source('frameworks/foundation/ns_string').partition('- (NSComparisonResult)compare:(id)other {')[2].partition('\n}')[0]
    checks['Default nil string comparison uses descending order']='compare_missing_string: true,' in opts and 'if other == nil && env.options.compare_missing_string {' in nil_order and 'return NSOrderedDescending;' in nil_order and 'cfg(' not in nil_order and 'nil_probe' not in nil_order
    checks['Default launch landscape respects declared conflicts']='keep_launch_landscape: true,' in opts and 'if env.options.keep_launch_landscape' in win and '|| explicit_launch_conflict(device, supports,' in win and '&& !env.framework_state.uikit.ui_view.ui_window.launch_layout_closed' in win
    checks['Bundle directory URL keeps escaped separator without test cwd']='initFileURLWithPath:bundle_path isDirectory:true' in nsb.partition('- (id)bundleURL {')[2].partition('\n}')[0] and 'return from_rust_string(env, component.to_owned());' in ur.partition('fn CFURLCopyPath(')[2].partition('\n}')[0] and '("/A B.app/", true, "/A%20B.app/")' in ur and 'test_resource_cwd: false,' in opts
    net=source('frameworks/cf_network/cf_host')
    streams=source('frameworks/foundation/ns_stream')
    http=source('frameworks/cf_network/cf_http_message')
    body=http.partition('fn CFHTTPMessageCreateRequest(')[2].partition('\n}')[0]
    checks['Valid offline request is built and returned']=(
        'export_c_func!(CFHTTPMessageCreateRequest(_, _, _, _))' in http
        and 0<body.find('if url.is_null() || request_method.is_null()')<body.find('NSMutableURLRequest alloc')<body.find('request initWithURL:url')<body.find('request setHTTPMethod:request_method')
        and body.rstrip().endswith('\n    request') and body.count('Ptr::null()')==1 and 'cfg(' not in body)
    checks['OpenFeint baseline substitution shared']=(
        'openfeint_compatibility_profile: OpenFeintCompatibilityProfile::Baseline,' in opts
        and '(name.starts_with("OpenFeint") && !allow_guest_openfeint)' in source('objc/classes')
        and '.guest_local_init();' in source('environment'))
    checks['Constructed requests have proxy discovery and memory streams']='export_c_func!(CFNetworkCopyProxiesForURL(_, _))' in net and 'kCFProxyTypeNone' in net and '+ (id)inputStreamWithData:(id)data' in streams and 'fn CFHTTPMessageCreateRequest(' in source('frameworks/cf_network/cf_http_message')
    arrays=source('frameworks/foundation/ns_array')
    objc=source('objc')
    plain=objc.partition('pub(crate) fn has_plain_array_storage')[2].partition('\n}')[0]
    checks['Shared enumeration retains customized accessors']=arrays.count('if let Some(n) = storage_batch(env, this, state, stackbuf, len)')==2 and 'body_trial()' not in arrays and 'if !crate::objc::has_plain_array_storage(env, this)' in arrays and all(t in plain for t in ('"_touchHLE_NSArray" | "_touchHLE_NSMutableArray"', '["count", "objectAtIndex:"]', 'matches!(m.imp, IMP::Host(_))')) and 'fn ns_array_storage_declines_replaced_primitive_accessors()' in objc
    nav=source('frameworks/uikit/ui_view_controller/ui_navigation_controller')
    decode=nav.partition('- (id)initWithCoder:')[2].partition('- (id)initWithRootViewController:')[0]
    checks['Archived navigation root waits for view access']=0<decode.find('if count == 1 {')<decode.find('defer_unloaded_root(env, this);')<decode.find('this setViewControllers:controllers') and all(word in nav for word in ('host.superclass.view == nil && host.navigation_stack.is_empty()', 'if host.defer_root && host.navigation_stack.len() == 1 { return; }','std::mem::take(&mut host.defer_root)','fn decoded_single_root_waits_for_container_then_appears_once()'))
    field=source('frameworks/uikit/ui_view/ui_control/ui_text_field')
    resign=field.partition('- (bool)resignFirstResponder {')[2].partition('@end')[0]
    owner='if env.framework_state.uikit.ui_responder.first_responder == this {'
    checks['Only the keyboard owner can hide it after notifications']=0<resign.find(owner)<resign.find('UIKeyboardWillHideNotification')<resign.rfind(owner)<resign.find('first_responder = nil;')<resign.find('window.stop_text_input();') and 'fn phase28_old_field_resignation_cannot_hide_a_new_keyboard()' in field
    teardown=field.partition('- (())dealloc {')[2].partition('msg_super!')[0]
    checks['Only retiring active fields clear keyboard focus']='if env.framework_state.uikit.ui_responder.first_responder == this {' in teardown and 'first_responder = nil;' in teardown
    edits=field.partition('pub fn handle_text(')[2].partition('pub fn handle_return(')[0].split('pub fn handle_backspace(')
    checks['Keep input alive through validation']=len(edits)==2 and all(0<e.find('crate::objc::retain(env, text_field)')<e.find('crate::objc::retain(env, curr_text)')<e.find('delegate textField:text_field shouldChange')<e.find('release(env, curr_text)')<e.find('release(env, text_field)') for e in edits)
    address=read(ref,'url')
    absolute=address.partition('- (id)absoluteString {')[2].partition('- (id)standardizedURL')[0]
    checks['Local response exposes file URL separately from decoded path']=all(k in absolute for k in ('return url_string(env, this);','this absoluteURL','serialized_file_path(')) and 'let base_string: id = msg![env; base_url absoluteString];' in address and 'match file_url_to_path(&resolved)' in address and 'let ns_path: id = msg![env; url path];' in read(ref,'data')
    nib=source('frameworks/uikit/ui_nib')
    checks['Archive-only button names']='let action = env.objc.register_host_selector(selector, &mut env.mem);' in nib
    touch=source('frameworks/uikit/ui_touch')
    checks['Window-scoped exclusive tracking']=all(k in touch for k in ('held.view != view && held.window == window','began-rejected-exclusive','(held.view).exclusive_touch','(view).exclusive_touch')) and 'exclusive_touch = exclusive;' in source('frameworks/uikit/ui_view')

    checks['Archived First Responder events resolve at dispatch']=all(k in nib for k in ('id == "IBFirstResponder"','first_responder = true','let destination = event_target(env, destination);','source addTarget:destination action:action','proxy.first_responder'))
    gl=source('frameworks/opengles/gles_guest')
    depth=gl.partition('fn sample_depth_storage(')[2].partition('fn glRenderbufferStorageMultisampleAPPLE(')[0].split('fn glRenderbufferStorageOES(',1)
    checks['Shared bounded observation of actual depth storage']=len(depth)==2 and 'samples < 3' in depth[0] and 'gles.GetRenderbufferParameterivOES(target, 0x8d54, &mut bits)' in depth[1] and 'Depth storage: requested=' in depth[1] and 'gles.GetError(' not in depth[1] and '#[cfg' not in depth[1]
    profile=re.search(r'const GUEST_EXTENSIONS: .*?= b"([^"]+)"',gl)
    native=source('gles/gles1_native')
    sensor=source('window').partition('pub fn get_acceleration(')[2].partition('\n    }')[0]
    checks['Physical tilt precedes simulated controller offsets']=0<sensor.find('accelerometer.get_data()')<sensor.find('return (x, y, z);')<sensor.find('options.x_tilt_offset')<sensor.find('options.y_tilt_offset')
    desktop=source('gles/gles1_on_gl2').partition('fn palette_entry_points_available(')[2].partition('\n    }')[0]
    checks['Translated palette checks real buffer capabilities']=all('gl21::'+k+'::is_loaded()' in desktop for k in ['BindBuffer','GetBufferParameteriv','GetBufferSubData']) and 'test_palette: false,' in opts and '!software_palette && !gles.palette_entry_points_available()' in gl
    checks['Check all four native palette functions before advertising']=all('gles11::'+key+'::is_loaded()' in native for key in ['CurrentPaletteMatrixOES','LoadPaletteFromModelViewMatrixOES','MatrixIndexPointerOES','WeightPointerOES']) and 'fn palette_entry_points_available(&self) -> bool;' in source('gles/gles_generic')
    checks['Avoid offering missing draw texture calls']=bool(profile and 'GL_OES_draw_texture' not in profile[1].split() and 'GL_OES_matrix_palette' in profile[1].split() and 'display-trace graphics palette=' in gl)
    checks['Single sample storage reported on both hosts']=bool(profile and 'GL_APPLE_framebuffer_multisample' not in profile[1].split() and 'GL_OES_framebuffer_object' in profile[1].split() and 'gles11::EXTENSIONS => GUEST_EXTENSIONS,' in gl)
    options=source('options')
    for name in ('test_move_callbacks','test_mounted_layout'):
        checks[name+' active by default']=name+': true,' in options and name+': false,' not in options
    view=source('frameworks/uikit/ui_view')
    commit=view.partition('+ (())commitAnimations {')[2].partition('let animations =')[0]
    checks['Unpaired animation commit exits before transaction lookup']='test_unpaired_view_commit' not in commit and bool(re.search(r'\n    }\s*(?://[^\n]*\s*)*if env.framework_state.uikit.ui_view.animation_block_count == 0\s*\{\s*return;\s*\}\s*(?://[^\n]*\s*)*$',commit)) and 'get_current_transaction' not in commit
    ctrl=source('frameworks/uikit/ui_view_controller')
    checks['Nested sibling remains attached']=('let keep_group = super::ui_view::shares_root_with_drawable(env, root, view);' in ctrl and 'test_nested_modal' not in ctrl and 'class_is_subclass_of(class, gl)' in view)
    for title,file,token in [
        ('Date fallback','date','if anotherDate == nil {'),
        ('Scanner fallback','scanner','if string == nil {'),
        ('Deferred empty argument','run_loop','if needs_empty_second_argument(&selector_name, argument) {'),
        ('Input stream from data','stream','+ (id)inputStreamWithData:(id)data'),
        ('Replace data range','data','replaceBytesInRange:(NSRange)range withBytes:(ConstVoidPtr)source length:')]:
        checks[title]=token in read(ref,file)
    for title,path,token in [
        ('Offline proxy lookup','cf_network/cf_host','export_c_func!(CFNetworkCopyProxiesForURL(_, _))'),
        ('HTTP Basic scheme','cf_network/cf_http_message','("_kCFHTTPAuthenticationSchemeBasic", HostConstant::NSString("Basic"))'),
        ('Percent decoding','core_foundation/cf_url','export_c_func!(CFURLCreateStringByReplacingPercentEscapesUsingEncoding(_, _, _, _))'),
        ('Display interval validation','core_animation/ca_display_link','if frameInterval < 1')]:
        body=source('frameworks/'+path)
        if token.startswith('export_c_func!'):
            body=body.partition('pub const FUNCTIONS: FunctionExports = &[')[2].partition('];')[0]
        elif token.startswith('("_kCF'):
            body=body.partition('pub const CONSTANTS: ConstantExports = &[')[2].partition('];')[0]
        checks[title]=token in body
    checks['Graphics release before window destruction']=graphics_lifetime(source('window'))
    checks['Motion receiver schedules and delivery']=motion_schedule(source('frameworks/uikit/ui_accelerometer'))
    motion=source('frameworks/uikit/ui_accelerometer').partition('fn handle_accelerometer(')[2]
    checks['Stop motion before teardown']='if env.quit_deadline.is_some() || env.return_to_app_picker' in motion.partition('let delegate =')[0]
    checks['Exclusive rejection reaches trace']=touch.count('"began-rejected-exclusive"')==2 and 'ui_touch.holds.started' in touch
    checks['Touch delivery evidence']='ui_touch::trace_delivery(self, action, touch, view, x, y)' in source('diagnostics') and 'touch-route seq=' in source('frameworks/uikit/ui_touch') and 'options.display_trace = true;' in source('lib')
    checks['Preserve shipped texture limit on both hosts']='driver.min(2048)' in gl and (gl.count('if pname == 0x0d33 {')==2 or (gl.count('if pname == 0x0d33 && env.options.trial_texture_limit {')==2 and 'trial_texture_limit: true,' in options and '#[cfg(windows)]\n    pub trial_texture_limit' not in options and '#[cfg(windows)]\n    if pname == 0x0d33' not in gl))
    window=source('window')
    checks['Physical contact timing']=window.count('contact_trace.record(direct_id, kind, timestamp);')==2 and 'touch-source contact=' in window
    checks['Touch and event use one timestamp']=source('frameworks/uikit/ui_touch').count('ui_event::new_event(env, all_touches, timestamp)')==3 and 'borrow.timestamp = timestamp;' in source('frameworks/uikit/ui_event') and 'systemUptime' not in source('frameworks/uikit/ui_event')
    gestures=source('frameworks/uikit/ui_gesture_recognizer')
    checks['Moving contact and pinch sample']=gestures.count('event_touch_for_view(env, event, view, delivered_phase)')==3 and 'recognizer).press.is_some()' in gestures and 'if host.phase != phase' in gestures and 'env.objc.borrow::<UIEventHostObject>(event).timestamp' in gestures
    checks['Pan vectors use consistent coordinates']=all('vector_in_view(env, view, '+key+')' in gestures for key in ('translation','velocity'))
    checks['Mixed finger batch']='dispatch_sample(env, Event::TouchesDown(starts), timestamp)' in source('frameworks/uikit/ui_touch')
    checks['Queued samples survive delivery']=queued_samples(window,source('frameworks/uikit'),source('frameworks/uikit/ui_touch'))
    checks['Playback signal and timing']='game-audio starts=' in window and 'meter::output(out);' in source('audio/openal')
    checks['AudioUnit drain resumes at fresh samples']='context.append_audio_unit_buffer(al_source, al_buffer)' in source('frameworks/audio_toolbox/audio_unit') and all(x in source('audio/openal') for x in ['fn append_audio_unit_buffer(', 'fn audio_unit_refill_after_drain_starts_at_fresh_samples(', 'fn audio_unit_refill_preserves_active_cursor_and_recycles_once('])
    player=source('frameworks/avfoundation/av_audio_player')
    checks['Replay finished sound without explicit stop']=all(key in player for key in ['host.drained = true;', '>(this).drained {', 'set_current_time = seek;', 'silent or changed replay after natural completion'])
    checks['Natural playback completion']='on_running_queue_drain(' in source('frameworks/avfoundation/av_audio_player') and 'player_drained' in source('frameworks/avfoundation/av_audio_player')
    movie=source('frameworks/media_player/movie_player')
    checks['Legacy movie controls follow temporary key window']=all(x in movie for x in [
        'host.legacy_controls && host.modal_owner == nil && host.view == nil',
        'host.previous_key_window = parent;', 'window makeKeyWindow', 'window resignKeyWindow',
        'previous makeKeyWindow', 'key_window.is_none()', 'fn legacy_movie_window_owns_controls_and_restores_key_on_finish_or_stop()'])
    image=source('frameworks/uikit/ui_image').partition('fn draw_ui_image(')[2].split('#[test]')[0]
    graphics=source('frameworks/uikit/ui_graphics')
    scope=wrapper_view.partition('- (())drawLayer:')[2].partition('UIGraphicsPopContext(env);')[0]
    checks['View image row order scoped to shared drawRect']=(
        0<scope.find('view_context.replace(context)')<scope.find('this drawRect:bounds')<scope.find('view_context = previous;')
        and 0<image.find('view_context == Some(context)')<image.find('draw_image_rows(env, context, rect, image, true);')<image.find('let transform =')
        and 'test_view_image_rows' not in graphics+scope+image+opts and '#[cfg(windows)]' not in scope+image
        and 'fn phase26_view_rows_follow_view_scope_only()' in graphics)
    checks['Upright top-down UIKit artwork']='env.options.test_atlas_rows' not in image and 'transform.a > 0.0 && transform.d < 0.0 && transform.b == 0.0 && transform.c == 0.0' in image and 'draw_image_rows(env, context, rect, image, true);' in image.partition('let transform =')[2] and 'CGContextDrawImage(env, context, rect, image);' in image
    directory=source('libc/dirent')
    checks['Directory descriptors']=all(x in directory for x in ('fd: i32,','directory_stream_fd(env, guest_path)','super::posix_io::close(env, fd)')) and 'fn directory_stream_fd(' in source('libc/posix_io')
    provider=source('frameworks/core_graphics/cg_data_provider').partition('fn CGDataProviderCreateWithCFData(')[2].partition('CFRetain(env, data);')[0]
    checks['Missing provider data']='if data.is_null()' in provider and 'return data;' in provider
    checks['Solid layer color path']='solid_layer_color(env, new_color_ref)' in source('frameworks/core_animation/ca_layer') and 'fn solid_layer_color(' in source('frameworks/uikit/ui_color')
    http=source('frameworks/cf_network/cf_http_message')
    checks['Streamed HTTP export']='export_c_func!(CFReadStreamCreateForStreamedHTTPRequest(_, _, _))' in http.partition('pub const FUNCTIONS: FunctionExports = &[')[2].partition('];')[0]
    checks['HTTP persistence key']='"_kCFStreamPropertyHTTPAttemptPersistentConnection"' in http.partition('pub const CONSTANTS: ConstantExports = &[')[2].partition('];')[0]
    checks['Explicit URL port']='url_port(&to_rust_string(env, ns_string))' in read(ref,'url').partition('- (id)port {')[2].partition('- (id)scheme')[0]
    def native(path):
        return subprocess.check_output(['git','-C',repo,'show',ref+':iphone/iDared32bit/'+path],encoding='utf8')
    swift=native('AppPicker.swift')
    preferences=native('PickerSessionSettings.swift')
    retire=swift.partition('if fps == -2 {')[2].partition('return 0')[0]
    drop=source('window').partition('impl Drop for Window {')[2].partition('if self.last_display_update')[0]
    checks['Retiring iOS window detaches only its keyboard observers']=all(t in retire for t in ('window.rootViewController','SDL_uikitviewcontroller','keyboardWillShowNotification','keyboardWillHideNotification','textDidChangeNotification','removeObserver(controller, name: name, object: nil)')) and 'idared_set_game_display(idared_game_display);' in native('SDL_uikit_main.c') and 'update(host, 0.0, 0.0, 0.0, 0.0, -2)' in drop and 'SDL_GetKeyboardFocus() == self.window.raw()' in drop and 'SDL_StopTextInput()' in drop
    classes=source('objc/classes')
    checks['Offline SDK version without enabling full social services']=all(t in classes for t in ('self.is_fake_class(sdk)', 'self.classes.get("OFOfflineService")','method.types == "@8@0:4"', 'IMP::Host(&LOCAL_VERSION)', 'env.bundle.bundle_version_optional()')) and 'openfeint_compatibility_profile: OpenFeintCompatibilityProfile::Baseline,' in options
    bridge=source('environment/app_picker/swiftui')
    order=('before icons','defer { appIcons.close() }','icon source ready','let model = PickerModel(input: input, icons: appIcons)','window.isHidden = true','window.rootViewController = nil','before icon release','model.releaseIcons()','after icon release','return strdup(model.result!)')
    checks['Picker retention check does not own previous UI']=all(('private weak var '+x+': AnyObject?') in preferences for x in ('window','controller','model')) and 'if let previous = pickerLifetime.previous' in swift and 'pickerLifetime.observe(window: window, controller: controller, model: model)' in swift and swift.index('if let previous = pickerLifetime.previous') < swift.index('pickerLifetime.observe(')
    checks['Separate catalog, controller and first visible frame costs']=all(('"'+label+'"') in swift and ('"'+label+'"') in bridge and ('"'+phase+'"') in bridge for label,phase in [('model ready','model-ready'),('controller ready','controller-ready'),('Swift bridge entry through first visible picker frame','first-visible')]) and 0<swift.find('let modelCreated = performanceNow()')<swift.find('"model ready"')<swift.find('let controllerStarted = performanceNow()')<swift.find('"controller ready"')<swift.find('window.makeKeyAndVisible()')
    checks['Bounded native icon lifetime and memory samples']=all(t in swift for t in order) and [swift.find(t) for t in order]==sorted(swift.find(t) for t in order) and 'model.icons[' not in swift and 'icons.image(at: index) ?? UIImage()' in swift and all('"'+t+'"' in bridge for t in ('before icons','icon source ready','before icon release','after icon release','after-pool'))
    eagl=source('frameworks/opengles/eagl')
    checks['Record actual color target during bounded presentation samples']=all(s in eagl for s in ['display-trace color-target', 'FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE_OES', 'FRAMEBUFFER_ATTACHMENT_OBJECT_NAME_OES', 'color_target(g, fb as GLint)', 'if env.options.display_trace && framebuffer_status == gles11::FRAMEBUFFER_COMPLETE_OES'])
    comp=source('frameworks/core_animation/composition')
    checks['Compare submitted and uploaded pixels on both hosts']='EAGL composite source' in eagl and 'EAGL composite upload' in comp and 'super::layer_sample(&pixels_vec)' in eagl and 'opengles::layer_sample(pixels)' in comp
    checks['Layer snapshots retain dimensions without copying frame data']='.layout_snapshot()' in source('frameworks/core_animation/animation') and 'self.presented_pixels.take()' in source('frameworks/core_animation/ca_layer')
    entry=source('lib')
    storage=source('fs').partition('fn launch_storage(')[2].partition('/// Get the absolute path')[0]
    checks['Launch storage counts before guest startup']=0<entry.find('display-trace launch-storage {}')<entry.find('let environment_started') and all(t in storage for t in ('preferences=', 'documents=', 'library_other=', 'caches=', 'self.lookup_node(self.home_directory())')) and 'std::fs' not in storage and 'fn launch_storage_counts_only_mounted_save_areas' in source('fs')
    checks['Full hosted revision linked']='option_env!("GITHUB_SHA")' in entry and 'iDared source revision {}' in entry
    checks['Report effective settings after launch arguments']=entry.find('options.compatibility_summary()')>entry.rfind('for option_arg in &option_args')>entry.find('let user_options_path')>0 and 'self.test_mounted_layout, self.test_move_callbacks, self.trial_texture_limit' in options
    if subprocess.run(['git','-C',repo,'cat-file','-e',ref+':src/phase1.rs'],stderr=subprocess.DEVNULL).returncode==0:
        replay=source('phase1')
        checks['No implicit scene, material or queue trials']='let (scene, materials, queue_trial) = replay_trials(probe);' in replay and 'x.set(scene && digest' in replay and 'x.set(queue_trial && live && digest' in replay and 'x.set(materials && (!scene || cordy_local()))' in replay and 'REPLAY_TRIALS scene=' in replay
    window=source('window')
    checks['Capture short Home taps between polls']=window.count('&mut home_tapped,')==2 and all(x in window for x in ('*home_tapped = true;', 'if home_tapped && self.enable_event_polling {','self.home_button_press = None;', 'fn home_quick_tap_survives_a_single_poll_without_repeating_on_hold()'))
    checks['Repeated Home fallback while active only']='self.pending_home.suspend();' in window and 'self.pending_home.delivered();' in window and 'self.enable_event_polling && self.high_priority_event.is_none()' in window and 'self.quit_deadline.is_none()' in source('environment') and 'w.unhandled_home_expired()' in source('environment')
    streams=source('libc/zlib')
    checks['Common gzip stream for block and byte reads']=all(x in streams for x in ('export_c_func!(gzgetc(_))','export_c_func!(gzread(_, _, _))','stream.data.get(stream.position)','stream.position += 1;')) and 'zlib::FUNCTIONS' in source('libc')
    picker=source('environment/app_picker')
    checks['Native ES2 default and phone override']=default_es2(source('options'),picker)
    priority=picker.partition('const DEVELOPMENT_VALIDATION_BUNDLE_IDENTIFIERS:')[2].partition('];')[0]
    checks['Reviewed picker identities and preferred copies']=hashlib.sha256(priority.encode()).hexdigest()=='e22ae1beeb929f38c18ab2110f962f1fc6b461e046f10253f87dc8881b512b55'
    checks['Priority group in both library paths']=picker.count('sort_picker_apps(&mut apps, timing);')==2 and 'assert_eq!(campaign.len(), 306);' in picker and '(!promoted.contains(&app.path), app.display_name.to_uppercase())' in picker
    checks['Picker values independent of game identity']='settings.launchValues(input.quickOptions)' in swift and 'func launchValues(_ options: [PickerQuickOption]) -> [Int]' in preferences and 'options.map { value(for: $0) }' in preferences and 'identifier' not in preferences and 'comparison_games' not in picker+bridge and 'Experimental settings' not in swift and '.tests' not in swift
    ui=source('frameworks/uikit')
    loop=read(ref,'run_loop')
    checks['Home errors separate from clean returns']='PickerReturnReason::TerminationError' in ui and 'PickerReturnReason::TerminationTimeout' in source('environment') and 'Self::TerminationError => "termination-error"' in window and 'Self::TerminationTimeout => "termination-timeout"' in window
    checks['Home completes before further guest timer dispatch']='env.quit_deadline.is_some() || env.return_to_app_picker' in ui and 'env.sleep(Duration::ZERO);' in loop.partition('let next_due = uikit::handle_events(env);')[2].partition('uikit::ui_view::layout_if_needed(env);')[0]
    checks['Icons requested by visible pages only']=all(x in swift for x in ('PickerPageCache<UIImage>(count: iconCount)', 'ForEach(visiblePages', 'model.icon(at: app)', 'iconCount == input.apps.count', 'icons.close()', 'Data(bytes: pixels')) and all(x in preferences for x in ('guard Thread.isMainThread, index >= 0, index < count, let source', 'source = nil', 'cache.removeAllObjects()', 'cache.countLimit = 96')) and 'appIcons.append' not in swift
    env=source('environment')
    checks['Final stalled frame and audio readings']='window.trace_game_end();' in env and all(k in window for k in ('game-pacing-end process_ms=', 'game-audio-end starts=', 'since_last_ms=', 'fn window_pacing_exit_distinguishes_wait_from_completed_frames'))

    checks['Resolved launch evidence after bundle settings']=env.find('display-trace resolved {}')>env.find('options.initial_orientation = requested_orientation;')>env.find('options.device_family = Some(device_family);')>0 and 'options.resolved_summary()' in env
    flags=set(re.findall(r'#\[cfg\(windows\)\]\s+pub (\w+): bool,',options))
    summary=options.partition('fn resolved_summary(')[2].partition('fn compatibility_summary(')[0]
    checks['Every desktop-only boolean recorded']=bool(flags) and flags == set(re.findall(r'\("(\w+)", self\.\1\)',summary))
    # Require an explicit review when a new option is introduced.
    declared=set(re.findall(r'^    (?:pub(?:\([^)]*\))? )?(\w+):',options.split('pub struct Options {',1)[1].split('\n}',1)[0],re.M))
    observed=set(re.findall(r'self\.(\w+)',options.split('fn resolved_summary(',1)[1].split('\n}',1)[0]))
    # Output paths, debugging and display helpers are deliberately excluded.
    excluded=set('explicit_flight_recorder diagnostic_watch_addresses fullscreen limited_npot scale_hack gdb_listen_addrs headless print_fps display_self_test display_trace force_composition popup_errors dumping_options dumping_file'.split())
    checks['All launch settings classified']=declared-observed==excluded and all(x in summary for x in ('gl_ignore=', 'clear_stack=', 'renderer_request=', 'locale_override=', 'tilt=', 'controls='))
    obj=source('frameworks/foundation/ns_object')
    parked=source('objc/objects')
    checks['Object reuse independent of Windows playback']=all(x in obj for x in ['if parked && env.objc.note_returned_dealloc','if env.objc.pool_checkout(']) and 'test_pool_reuse' not in options and 'pool=guarded' in options and all(x in parked for x in ['origin.thread != thread','origin.returned != self.pool_methods','origin.inside_dealloc || origin.returned.is_some()','phase28_pool_needs_completed_custom_dealloc_and_same_class_allocator'])
    retired=options.partition('Both hosts accept saved 2.61 opt-ins')[2].partition('return Ok(true);')[0]
    checks['Read retired 2.61 options on either platform']=all('--test-'+k+'"' in retired for k in ('atlas-rows','view-image-rows','array-file','nil-scanner','nil-date','layer-color','launch-views')) and '#[cfg' not in retired and 'pub test_array_file:' not in options
    checks['Resolved save and runtime profiles']=all(x in summary for x in ('self.user_defaults_compatibility_profile.as_str()', 'self.openfeint_compatibility_profile.as_str()', 'self.fps_limit','self.direct_memory_access && self.active_write_watches().is_empty()', 'self.diagnostic_campaign.as_str()'))
    checks['Bounded view input policy trace']='touch-policy view=' in source('frameworks/uikit/ui_view') and 'touch_policy_events < 32' in source('frameworks/uikit/ui_view')
    meter=source('audio/openal')
    checks['Both hosts report scheduler work with frame intervals']=window.count('guest_quanta=')>=2 and 'window.record_guest_quantum();' in env.partition('if self.remaining_ticks == Some(0) {')[2].partition('#[cfg(windows)]')[0] and 'fn window_pacing_counts_guest_budgets_only_in_current_window()' in window
    checks['Measure drained refills on both hosts']='meter::refill(resume, src.queue.len());' in meter and 'if stopped && queued != 0' in meter and window.count('unit_blocks={blocks} drained_pending={stale}')==2 and 'UNIT_REFILL {now} unit_blocks={blocks} drained_pending={stale}' in source('phase1')
    checks['Sustained mixed signal on both hosts']='ENERGY.add(samples.len(), sum)' in meter and 'meter::rms()' in window and 'meter::rms()' in source('phase1')
    route=swift.partition('func observeAudioRoute()')[2].partition('func leavePicker()')[0]
    checks['Phone route type and level only']=all(x in route for x in ('portType.rawValue', 'level='+chr(92)+'(session.outputVolume)', 'audioChecksLeft -= 1')) and 'SceneTrace.shared.observeAudioRoute()' in swift and not any(x in route for x in ('portName','setActive','setCategory'))
    checks['Editable and persisted startup tags']=all(t in swift for t in ('static let startupTags: [AppFilter] = [.startupFlip, .instantLaunch, .logoFlash, .steadyLogo]', 'ForEach(AppFilter.startupTags', 'model.toggleStartupTag(tag, for: app)', 'return hasStartupTag(appFilter, for: index)', 'startupOverrides[key]?[tag.rawValue] ??', 'UserDefaults.standard.set(startupOverrides, forKey: "AppPickerStartupTagsV1")')) and all('.'+k+': [' in swift for k in ('startupFlip','instantLaunch','logoFlash','steadyLogo'))
    checks['FPS outside game and awake preference']=all(t in swift for t in ('safe.contains($0) && !$0.intersects(game.insetBy','ShowLiveFPS','KeepGamesAwake', 'label.isUserInteractionEnabled = false')) and 'awake != 0' in window and 'self.pacing.reading(now)' in window
    link='iphone/DefaultOptions.txt'
    def blob(path):
        return subprocess.check_output(['git','-C',repo,'show',ref+':'+path])
    checks['Shared settings link']=subprocess.check_output(['git','-C',repo,'ls-tree',ref,'--',link]).startswith(b'120000 blob ') and blob(link)==b'../touchHLE_default_options.txt'
    project=blob('iphone/iDared32bit.xcodeproj/project.pbxproj').decode()
    crates=['touchHLE.xcodeproj/project.pbxproj','src/version/touchHLE_version.xcodeproj/project.pbxproj']
    checks['Xcode respects the reviewed dependency lock']=all(blob(x).count(b'cargo build ')==blob(x).count(b'cargo build --locked --manifest-path')==1 for x in crates)
    checks['Both SDL bindings use the reviewed revision']=blob('Cargo.lock').count(b'git+https://github.com/iDared32bit-emu/rust-sdl2?branch=touchhle-ios-host#50a369c061496c25f32f965172d67282d4623b63')==2
    checks['SDL source agrees with the reviewed binding']=subprocess.check_output(['git','-C',repo,'ls-tree',ref,'--','vendor/SDL']).startswith(b'160000 commit 701a47dc7e626b3142ccdfc26a07db2c43a91c02')
    resources=project.split('/* Begin PBXResourcesBuildPhase section */')[-1].split('/* End PBXResourcesBuildPhase section */')[0]
    checks['Phone packages shared settings']=bool(re.search(r'path = DefaultOptions[.]txt; sourceTree = SOURCE_ROOT;',project)) and 'DefaultOptions.txt in Resources' in resources
    defaults=subprocess.check_output(['git','-C',repo,'show',ref+':touchHLE_default_options.txt'],encoding='utf8')
    checks['No game-specific diagnostic activation']=all('--diagnostic' not in line.split('#')[0] for line in defaults.splitlines())
    checks['No memory watch overhead without recording']='if self.diagnostics { &self.diagnostic_watch_addresses } else { &[] }' in options and 'options.direct_memory_access && options.active_write_watches().is_empty()' in env and 'mem.configure_guest_write_watches(options.active_write_watches())' in env
    checks['Campaign off releases implicit recorder']=options.count('self.diagnostics = self.explicit_flight_recorder || self.diagnostic_campaign.is_enabled();')==2
    checks['Platform conditions and test hooks match the reviewed baseline']=signature(host_review(ref))==REVIEWED_HOST_SIGNATURE
    print(ref)
    for label,passed in checks.items():print('  ', 'present' if passed else 'REVIEW',label)
    return all(checks.values())
if __name__=='__main__':
    outcomes=[audit(ref) for ref in sys.argv[1:] or ['HEAD']]
    sys.exit(0 if all(outcomes) else 1)
