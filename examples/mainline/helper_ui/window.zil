// A bounded synchronous resource kernel, without a platform window or GPU.
import io;
import helpers;

struct Model { count: i32, frames: i32, dirty: bool, }
struct Surface { width: i32, height: i32, }
struct Subscription { active: bool, }
impl Drop for Model { fn drop(self~) { io.emit(77); } }
impl Drop for Surface { fn drop(self~) { io.emit(83); } }
impl Drop for Subscription { fn drop(self~) { io.emit(85); } }

pub struct Window {
    model: Model,
    surface: Surface,
    subscription: Subscription,
    identity: i32 = 1,
}

pub fn create() -> Window {
    // Written order differs from declaration/drop order.
    return Window {
        surface: Surface { width: 80, height: 24 },
        model: Model { count: 0, frames: 0, dirty: true },
        subscription: Subscription { active: true }
    };
}

pub fn relay(window: Window) -> Window { return window; }

pub fn frame(window: Window, command: i32) -> Window {
    var w = window;
    if command == 43 && w.model.count < 50 {
        w.model.count = w.model.count + 1;
        w.model.dirty = true;
    }
    if command == 45 && w.model.count > -50 {
        w.model.count = w.model.count - 1;
        w.model.dirty = true;
    }
    if command == 114 { w.model.dirty = true; }
    let surface = w.surface^;
    let subscription = w.subscription^;
    let state_ro = w.model^;
    let view = () => state_ro.count;
    let should_draw = state_ro.dirty && subscription.active && surface.width > 0 && surface.height > 0;
    if should_draw {
        io.number(helpers.sample_twice(view^));
        io.emit(10);
    }
    if should_draw {
        w.model.frames = w.model.frames + 1;
        w.model.dirty = false;
    }
    return w;
}

pub fn finish(window: Window) -> i32 {
    let state = window.model^;
    io.emit(35);
    io.number(state.frames);
    io.emit(10);
    return window.identity - 1;
}
