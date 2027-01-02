// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
//! Compact archived tab controllers. Keep the actual child controllers lazy.
use super::UIViewControllerHostObject;
use crate::frameworks::uikit::{ui_bar_item::UIBarItemHostObject,ui_view::{UIViewHostObject,ui_control::UIControlEventTouchUpInside}};
use crate::frameworks::foundation::{ns_string::get_static_str, NSInteger, NSUInteger};
use crate::frameworks::core_graphics::{CGRect, CGPoint, CGSize};
use crate::objc::{id,nil,objc_classes,impl_HostObject_with_superclass,msg,msg_class,msg_super,release,retain,NSZonePtr,ClassExports};
use crate::Environment;

#[derive(Default)]
struct TabContainer {
    superclass: UIViewControllerHostObject,
    children: id,
    bar: id,
    selected: NSUInteger,
    delegate: id, // assign
    mounted: id, // weak, owned by children
    buttons: Vec<id>,
}
impl_HostObject_with_superclass!(TabContainer);

#[derive(Default)]
struct Bar {
    superclass: UIViewHostObject,
    items: id,
    selected_item: id,
}
impl_HostObject_with_superclass!(Bar);

fn child_at(env: &mut Environment, tabs:id, index:NSUInteger) -> id {
    let array = env.objc.borrow::<TabContainer>(tabs).children;
    let count: NSUInteger = msg![env; array count];
    if index < count { msg![env; array objectAtIndex:index] } else { nil }
}

fn mount(env: &mut Environment, tabs:id, index:NSUInteger) {
    let child = child_at(env, tabs, index);
    if child == nil { return; }
    let host = env.objc.borrow_mut::<TabContainer>(tabs);
    host.selected = index;
    let root = host.superclass.view;
    if root == nil || host.mounted == child { return; }
    let old = std::mem::replace(&mut host.mounted, child);
    let bar = host.bar;
    let buttons = host.buttons.clone();
    if old != nil {
        let view: id = msg![env; old view];
        () = msg![env; old viewWillDisappear:false];
        () = msg![env; view removeFromSuperview];
        () = msg![env; old viewDidDisappear:false];
    }
    let mut rect: CGRect = msg![env; root bounds];
    let bar_rect: CGRect = msg![env; bar frame];
    rect.size.height = (rect.size.height - bar_rect.size.height).max(0.0);
    let view: id = msg![env; child view];
    if env.objc.borrow::<TabContainer>(tabs).mounted != child { return; }
    () = msg![env; view setFrame:rect];
    () = msg![env; child viewWillAppear:false];
    () = msg![env; root addSubview:view];
    () = msg![env; root bringSubviewToFront:bar];
    let item: id = msg![env; child tabBarItem];
    env.objc.borrow_mut::<Bar>(bar).selected_item = item;
    for (i,b) in buttons.into_iter().enumerate() {
        let color: id = if i==index as usize {msg_class![env; UIColor darkGrayColor]} else {msg_class![env; UIColor blackColor]};
        () = msg![env; b setBackgroundColor:color];
    }
    () = msg![env; child viewDidAppear:false];
}

fn clear_tabs(env: &mut Environment, this: id, children: id, buttons: Vec<id>) {
    if !buttons.is_empty() {
        let action = env.objc.register_host_selector("_touchHLE_tab:".into(), &mut env.mem);
        for button in buttons {
            () = msg![env; button removeTarget:this action:action forControlEvents:UIControlEventTouchUpInside];
            () = msg![env; button removeFromSuperview];
            release(env,button);
        }
    }
    let count: NSUInteger = msg![env; children count];
    for i in 0..count {
        let child: id = msg![env; children objectAtIndex:i];
        let state=env.objc.borrow_mut::<UIViewControllerHostObject>(child);
        if state.parent_view_controller==this { state.parent_view_controller=nil; }
    }
}

fn layout_tabs(env: &mut Environment, this: id, root: id) {
    let host=env.objc.borrow::<TabContainer>(this);
    let (bar,children,selected) = (host.bar,host.children,host.selected);
    let count: NSUInteger = msg![env; children count];
    if bar!=nil && count>0 {
        let bounds: CGRect = msg![env; root bounds];
        let archived: CGRect = msg![env; bar bounds];
        let h = archived.size.height.min(bounds.size.height).max(0.0);
        let rect = CGRect{origin:CGPoint{x:0.0,y:bounds.size.height-h},size:CGSize{width:bounds.size.width,height:h}};
        () = msg![env; bar setFrame:rect];
        () = msg![env; bar setAutoresizingMask:10u32];
        () = msg![env; root addSubview:bar];
        let w = bounds.size.width / count as f32;
        let action = env.objc.register_host_selector("_touchHLE_tab:".into(), &mut env.mem);
        let font: id = msg_class![env; UIFont boldSystemFontOfSize:11.0f32];
        for i in 0..count {
            let child: id = msg![env; children objectAtIndex:i];
            let item: id = msg![env; child tabBarItem];
            let title: id = msg![env; item title];
            let image: id = msg![env; item image];
            let enabled: bool = item==nil || msg![env; item isEnabled];
            let r=CGRect{origin:CGPoint{x:w*i as f32,y:0.0},size:CGSize{width:w,height:h}};
            let button: id = msg_class![env; UIButton alloc];
            let button: id = msg![env; button initWithFrame:r];
            () = msg![env; button setTag:(i as NSInteger)];
            () = msg![env; button setEnabled:enabled];
            () = msg![env; button addTarget:this action:action forControlEvents:UIControlEventTouchUpInside];
            () = msg![env; bar addSubview:button];
            if image!=nil {
                let icon: id = msg_class![env; UIImageView alloc];
                let icon: id = msg![env; icon initWithImage:image];
                let inset: crate::frameworks::uikit::ui_geometry::UIEdgeInsets = msg![env; item imageInsets];
                let center = CGPoint {
                    x: (w + inset.left - inset.right) * 0.5,
                    y: (h - if title == nil { 0.0 } else { 14.0 } + inset.top - inset.bottom) * 0.5,
                };
                () = msg![env; icon setCenter:center];
                () = msg![env; icon setUserInteractionEnabled:false];
                () = msg![env; button addSubview:icon];
                release(env,icon);
            }
            let caption=CGRect{origin:CGPoint{x:0.0,y:h-15.0},size:CGSize{width:w,height:15.0}};
            let label: id = msg_class![env; UILabel alloc];
            let label: id = msg![env; label initWithFrame:caption];
            () = msg![env; label setFont:font];
            let white: id = msg_class![env; UIColor whiteColor];
            let clear: id = msg_class![env; UIColor clearColor];
            () = msg![env; label setBackgroundColor:clear];
            () = msg![env; label setTextColor:white];
            () = msg![env; label setText:title];
            () = msg![env; label setTextAlignment:(crate::frameworks::uikit::ui_font::UITextAlignmentCenter)];
            () = msg![env; label setUserInteractionEnabled:false];
            () = msg![env; button addSubview:label];
            release(env,label);
            env.objc.borrow_mut::<TabContainer>(this).buttons.push(button);
        }
        mount(env,this,selected);
    }
}

pub const CLASSES: ClassExports = objc_classes! {
(env, this, _cmd);

@implementation UITabBarItem: UIBarItem
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this,Box::<UIBarItemHostObject>::default(),&mut env.mem)
}
- (id)initWithTitle:(id)title image:(id)image tag:(NSInteger)tag {
    let item: id = msg_super![env; this init];
    if item != nil {
        let copied: id = msg![env; title copy];
        () = msg![env; item setTitle:copied];
        release(env, copied);
        () = msg![env; item setImage:image];
        () = msg![env; item setTag:tag];
    }
    item
}
- (id)initWithCoder:(id)coder {
    let key = get_static_str(env,"UITitle");
    let title: id = msg![env; coder decodeObjectForKey:key];
    let key = get_static_str(env,"UIImage");
    let image: id = msg![env; coder decodeObjectForKey:key];
    () = msg![env; this setTitle:title];
    () = msg![env; this setImage:image];
    let key = get_static_str(env,"UIEnabled");
    if msg![env; coder containsValueForKey:key] {
        let enabled: bool = msg![env; coder decodeBoolForKey:key];
        () = msg![env; this setEnabled:enabled];
    }
    this
}
- (())dealloc {
    let state=std::mem::take(env.objc.borrow_mut::<UIBarItemHostObject>(this));
    release(env,state.title);
    release(env,state.image);
    msg_super![env; this dealloc]
}
@end

@implementation UITabBar: UIView
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this,Box::<Bar>::default(),&mut env.mem)
}
- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    let key = get_static_str(env,"UIItems");
    let items: id = msg![env; coder decodeObjectForKey:key];
    retain(env,items);
    env.objc.borrow_mut::<Bar>(this).items = items;
    this
}
- (id)items { env.objc.borrow::<Bar>(this).items }
- (id)selectedItem { env.objc.borrow::<Bar>(this).selected_item }
- (())dealloc {
    let items = env.objc.borrow::<Bar>(this).items;
    release(env,items);
    msg_super![env; this dealloc]
}
@end

@implementation UITabBarController: UIViewController
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this,Box::<TabContainer>::default(),&mut env.mem)
}
- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];
    let key = get_static_str(env,"UIViewControllers");
    let mut children: id = msg![env; coder decodeObjectForKey:key];
    if children == nil {
        let key = get_static_str(env,"UIChildViewControllers");
        children = msg![env; coder decodeObjectForKey:key];
    }
    let key = get_static_str(env,"UITabBar");
    let bar: id = msg![env; coder decodeObjectForKey:key];
    retain(env,children);
    retain(env,bar);
    let host=env.objc.borrow_mut::<TabContainer>(this);
    host.children=children;
    host.bar=bar;
    let n: NSUInteger = msg![env; children count];
    for i in 0..n {
        let child: id = msg![env; children objectAtIndex:i];
        env.objc.borrow_mut::<UIViewControllerHostObject>(child).parent_view_controller=this;
    }
    this
}
- (id)tabBar {
    let existing = env.objc.borrow::<TabContainer>(this).bar;
    if existing != nil { return existing; }
    let bar: id = msg_class![env; UITabBar alloc];
    let frame = CGRect { origin: CGPoint{x:0.0,y:0.0}, size: CGSize{width:320.0,height:49.0} };
    let bar: id = msg![env; bar initWithFrame:frame];
    env.objc.borrow_mut::<TabContainer>(this).bar = bar;
    bar
}
- (())setViewControllers:(id)controllers {
    () = msg![env; this setViewControllers:controllers animated:false];
}
- (())setViewControllers:(id)controllers animated:(bool)_animated {
    let children: id = msg![env; controllers copy];
    let previous: id = msg![env; this selectedViewController];
    let bar: id = msg![env; this tabBar];
    let state = env.objc.borrow_mut::<TabContainer>(this);
    let old = std::mem::replace(&mut state.children, children);
    let mounted = std::mem::replace(&mut state.mounted, nil);
    let buttons = std::mem::take(&mut state.buttons);
    let root = state.superclass.view;
    if mounted != nil {
        let view: id = msg![env; mounted view];
        () = msg![env; view removeFromSuperview];
    }
    clear_tabs(env, this, old, buttons);
    let count: NSUInteger = msg![env; children count];
    let mut selected = 0;
    let mut items = Vec::new();
    for i in 0..count {
        let child: id = msg![env; children objectAtIndex:i];
        env.objc.borrow_mut::<UIViewControllerHostObject>(child).parent_view_controller = this;
        if child == previous { selected = i; }
        let mut item: id = msg![env; child tabBarItem];
        if item == nil {
            let title: id = msg![env; child title];
            let new_item: id = msg_class![env; UITabBarItem alloc];
            item = msg![env; new_item initWithTitle:title image:nil tag:0i32];
            () = msg![env; child setTabBarItem:item];
            release(env, item);
        }
        items.push(retain(env,item));
    }
    let selected_item = items.get(selected as usize).copied().unwrap_or(nil);
    let items = crate::frameworks::foundation::ns_array::from_vec(env,items);
    let state = env.objc.borrow_mut::<Bar>(bar);
    state.selected_item = selected_item;
    let old_items = std::mem::replace(&mut state.items,items);
    env.objc.borrow_mut::<TabContainer>(this).selected = selected;
    release(env, old_items);
    release(env, old);
    if root != nil { layout_tabs(env, this, root); }
}
- (id)viewControllers { env.objc.borrow::<TabContainer>(this).children }
- (id)delegate { env.objc.borrow::<TabContainer>(this).delegate }
- (())setDelegate:(id)delegate { env.objc.borrow_mut::<TabContainer>(this).delegate = delegate; }
- (())setSelectedViewController:(id)controller {
    let array = env.objc.borrow::<TabContainer>(this).children;
    let count: NSUInteger = msg![env; array count];
    for i in 0..count {
        if child_at(env, this, i) == controller {
            mount(env, this, i);
            break;
        }
    }
}
- (NSUInteger)selectedIndex { env.objc.borrow::<TabContainer>(this).selected }
- (id)selectedViewController {
    let i = env.objc.borrow::<TabContainer>(this).selected;
    child_at(env,this,i)
}
- (())setSelectedIndex:(NSUInteger)index { mount(env,this,index); }
- (())_touchHLE_tab:(id)button {
    let index: NSInteger = msg![env; button tag];
    let index = index as NSUInteger;
    let child = child_at(env, this, index);
    if child == nil { return; }
    retain(env, this);
    retain(env, child);
    let delegate = env.objc.borrow::<TabContainer>(this).delegate;
    let check = env.objc.register_host_selector(
        "tabBarController:shouldSelectViewController:".to_string(), &mut env.mem);
    let asks: bool = msg![env; delegate respondsToSelector:check];
    let allowed: bool = !asks || msg![env; delegate tabBarController:this shouldSelectViewController:child];
    if allowed && child_at(env, this, index) == child {
        mount(env,this,index);
        let selected: id = msg![env; this selectedViewController];
        let delegate = env.objc.borrow::<TabContainer>(this).delegate;
        let notify = env.objc.register_host_selector(
            "tabBarController:didSelectViewController:".to_string(), &mut env.mem);
        let responds: bool = msg![env; delegate respondsToSelector:notify];
        if selected == child && responds {
            () = msg![env; delegate tabBarController:this didSelectViewController:child];
        }
    }
    release(env, child);
    release(env, this);
}
- (())loadView {
    let screen: id = msg_class![env; UIScreen mainScreen];
    let frame: CGRect = msg![env; screen applicationFrame];
    let root: id = msg_class![env; UIView alloc];
    let root: id = msg![env; root initWithFrame:frame];
    () = msg![env; this setView:root];
    layout_tabs(env, this, root);
    release(env,root);
}
- (())dealloc {
    let host=env.objc.borrow_mut::<TabContainer>(this);
    let (bar,children,buttons)=(host.bar,host.children,std::mem::take(&mut host.buttons));
    clear_tabs(env, this, children, buttons);
    release(env,children);
    release(env,bar);
    msg_super![env; this dealloc]
}
@end
};

#[test]
fn phase28_tabs_keep_children_lazy_and_release_items() {
    use crate::frameworks::foundation::ns_array;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let parent: id = msg_class![env; UITabBarController alloc];
    let a: id = msg_class![env; UIViewController alloc];
    let b: id = msg_class![env; UIViewController alloc];
    let item: id = msg_class![env; UITabBarItem alloc];
    let title = get_static_str(env, "Library");
    let image: id = msg_class![env; UIImage new];
    let item: id = msg![env; item initWithTitle:title image:image tag:(-7i32)];
    let actual: id = msg![env; item title];
    let tag: NSInteger = msg![env; item tag];
    let icon: id = msg![env; item image];
    assert_eq!((actual, tag, icon), (title, -7, image));
    assert_eq!(env.objc.refcount_for_diagnostics(image), Some(2));
    () = msg![env; b setTabBarItem:item];
    () = msg![env; b setTabBarItem:item];
    let items=ns_array::from_vec(env,vec![a,b]);
    () = msg![env; parent setViewControllers:items animated:true];
    release(env,items);
    let first: id = msg![env; parent selectedViewController];
    assert_eq!(first,a);
    () = msg![env; parent setDelegate:a];
    let assigned: id = msg![env; parent delegate];
    assert_eq!(assigned, a);
    () = msg![env; parent setSelectedViewController:b];
    let index: NSUInteger = msg![env; parent selectedIndex];
    assert_eq!(index, 1);
    () = msg![env; parent setDelegate:nil];
    () = msg![env; parent setSelectedIndex:1u32];
    () = msg![env; parent setSelectedIndex:2u32];
    let second: id = msg![env; parent selectedViewController];
    assert_eq!(second,b);
    let loaded: bool = msg![env; b isViewLoaded];
    assert!(!loaded);
    assert_eq!(env.objc.refcount_for_diagnostics(item), Some(3));
    release(env,parent);
    assert_eq!(env.objc.refcount_for_diagnostics(item), Some(1));
    release(env,item);
    assert_eq!(env.objc.refcount_for_diagnostics(image), Some(1));
    release(env,image);
    release(env,pool);
    env.mem.free(stack);
}
