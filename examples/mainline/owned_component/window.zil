// Entire component stays inside one returned, inline owning environment.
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
fn refresh(old: Surface) -> Surface {
    return Surface { width: old.width + 1 };
}
pub fn handler() -> #Fn~(i32) -> i32!events.Fault {
    var app = create();
    return move (code) => {
        if code == 35 { return app.model.frames; }
        let command = events.decode(code)!;
        let state = app.model~;
        if command == 43 && state.count < 50 { state.count += 1; state.dirty = true; }
        if command == 45 && state.count > -50 { state.count -= 1; state.dirty = true; }
        if command == 114 {
            app.surface = Surface { width: 80 };
            state.dirty = true;
        }
        if command == 116 {
            app.surface = refresh(app.surface);
            state.dirty = true;
        }
        if command == 98 {
            if app.serial == 0 { let removed = app.surface; app.serial = 1; }
            else { app.serial = 0; }
            app.surface = Surface { width: 80 };
            state.dirty = true;
        }
        if command == 102 {
            // Error exits while the original field is still complete.
            app.surface = Surface { width: 80 + events.prepare(command, 102)! };
        }
        if state.dirty && app.surface.width > 0 && app.subscription.active {
            state.frames += 1;
            state.dirty = false;
        }
        return state.count;
    };
}
