/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Media volume view. The virtual device has fixed unity output gain.

use crate::frameworks::core_graphics::CGRect;
use crate::objc::{id, msg, msg_class, msg_super, nil, objc_classes, release, ClassExports};

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation MPVolumeView: UIView

- (id)initWithFrame:(CGRect)frame {
    let view: id = msg_super![env; this initWithFrame:frame];
    if view != nil {
        // Expose a read-only indicator. A guest may inspect the slider,
        // but must never change the host computer's volume.
        let bounds: CGRect = msg![env; view bounds];
        let slider: id = msg_class![env; UISlider alloc];
        let slider: id = msg![env; slider initWithFrame:bounds];
        () = msg![env; slider setAutoresizingMask:18u32];
        () = msg![env; slider setValue:1.0f32];
        () = msg![env; slider setEnabled:false];
        () = msg![env; view addSubview:slider];
        release(env, slider);
    }
    view
}

@end

};

#[test]
fn volume_view_exposes_read_only_slider() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let view: id = msg_class![env; MPVolumeView new];
    let children: id = msg![env; view subviews];
    let slider: id = msg![env; children objectAtIndex:0u32];
    let enabled: bool = msg![env; slider isEnabled];
    let value: f32 = msg![env; slider value];
    assert!(!enabled);
    assert_eq!(value, 1.0);
    release(env, view);
    () = msg![env; pool drain];
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}
