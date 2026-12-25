// Synchronous component update kernel; no platform window or GPU yet.
import io;
import events;
struct Model { count: i32, frames: i32, dirty: bool, }
struct Surface { width: i32, }
struct Subscription { active: bool, }
impl Drop for Model { fn drop(self~) { io.emit(77); } }
impl Drop for Surface { fn drop(self~) { io.emit(83); } }
impl Drop for Subscription { fn drop(self~) { io.emit(85); } }
struct Window {
    model: Model,
    surface: Surface,
    subscription: Subscription,
    serial: i32 = 0,
}
fn create() -> Window {
    return Window {
        surface: Surface { width: 80 },
        model: Model { count: 0, frames: 0, dirty: true },
        subscription: Subscription { active: true }
    };
}
fn relay(window: Window) -> Window { return window; }
fn refresh(old: Surface) -> Surface {
    return Surface { width: old.width + 1 };
}
fn render(window: Window) -> Window {
    var w = window;
    let should_draw = w.model.dirty && w.surface.width > 0 && w.subscription.active;
    if should_draw {
        let state_ro = w.model^;
        let view = () => state_ro.count;
        io.number(view());
        io.emit(10);
    }
    if should_draw {
        w.model.frames += 1;
        w.model.dirty = false;
    }
    return w;
}
fn finish(window: Window) -> i32 {
    io.emit(35);
    io.number(window.model.frames);
    io.emit(10);
    return 0;
}
pub fn run() -> i32!events.Fault {
    var app = relay(create());
    app = render(app);
    for i in 0..128 {
        let code = io.read();
        if code < 0 || code == 113 { return finish(app); }
        if code == 10 || code == 13 || code == 32 { continue; }
        let command = events.decode(code)!;
        if command == 43 && app.model.count < 50 { app.model.count += 1; app.model.dirty = true; }
        if command == 45 && app.model.count > -50 { app.model.count -= 1; app.model.dirty = true; }
        if command == 114 {
            app.surface = Surface { width: 80 };
            app.model.dirty = true;
        }
        if command == 116 {
            app.surface = refresh(app.surface);
            app.model.dirty = true;
        }
        if command == 98 {
            if app.serial == 0 { let removed = app.surface; app.serial = 1; }
            else { app.serial = 0; }
            // One path has an empty field; the other still owns the old one.
            app.surface = Surface { width: 80 };
            app.model.dirty = true;
        }
        if command == 102 {
            // Preparation fails before old-surface cleanup.
            app.surface = Surface { width: 80 + events.prepare(command, 102)! };
        }
        app = render(app);
    }
    return .err(events.Fault.Limit);
}
