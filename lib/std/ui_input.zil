import std.string;
import std.ui_layout as layout;
import std.utf8;

// Platform adapters convert their indexing units to Unicode scalar offsets.
// The caller increments document revision on every committed document edit.
pub enum Status { Done, Inactive, Stale, }
pub struct Composition {
    text: string.String,
    active: bool, begin: i64, end: i64, cursor: i64, revision: u64,
}

pub fn new() -> Composition {
    return Composition { text: string.empty(), active: false, begin: 0, end: 0, cursor: 0, revision: 0u64 };
}

pub fn active(session: Composition^) -> bool { return session.active; }
pub fn cursor(session: Composition^) -> i64 { return session.cursor; }
pub fn preedit(session: Composition^) -> [u8]^ { return string.as_bytes(session.text^); }

// Starting a new session replaces previous preedit only after range validation.
pub fn begin(session: Composition~, document: string.String^, first: i64, last: i64, revision: u64) -> Status!string.Error {
    let length = string.scalar_len(document);
    if first < 0 || last < first || last > length { return .err(string.Error.Range); }
    string.clear(session.text~);
    session.active = true; session.begin = first; session.end = last; session.cursor = 0; session.revision = revision;
    return Status.Done;
}

// Update never touches the committed document. Invalid UTF8/cursor, limits and
// allocation failure leave the previous preedit and cursor unchanged.
pub fn update(session: Composition~, text: [u8]^, cursor: i64, byte_limit: i64) -> Status!string.Error {
    if !session.active { return Status.Inactive; }
    let validated = utf8.locate(text, 0, cursor);
    if validated.error >= 0 { return .err(string.Error.InvalidUtf8); }
    if cursor < 0 || validated.last < 0 { return .err(string.Error.Range); }
    let old = string.scalar_len(session.text^);
    string.replace(session.text~, 0, old, text, byte_limit)!;
    session.cursor = cursor;
    return Status.Done;
}

pub fn cancel(session: Composition~) -> Status {
    if !session.active { return Status.Inactive; }
    string.clear(session.text~); session.active = false; session.cursor = 0;
    return Status.Done;
}

// A stale revision leaves both values unchanged for the caller to cancel or
// restart. Commit may differ from preedit, as actual platform IMEs permit.
pub fn commit(session: Composition~, document: string.String~, revision: u64, text: [u8]^, byte_limit: i64) -> Status!string.Error {
    if !session.active { return Status.Inactive; }
    if revision != session.revision { return Status.Stale; }
    string.replace(document, session.begin, session.end, text, byte_limit)!;
    string.clear(session.text~); session.active = false; session.cursor = 0;
    return Status.Done;
}

pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl Modifiers {
    pub fn none() -> Modifiers {
        return Modifiers { shift: false, ctrl: false, alt: false };
    }

    pub fn shift_only() -> Modifiers {
        return Modifiers { shift: true, ctrl: false, alt: false };
    }

    pub fn new(shift: bool, ctrl: bool, alt: bool) -> Modifiers {
        return Modifiers { shift: shift, ctrl: ctrl, alt: alt };
    }
}

pub enum KeyCode {
    Tab,
    Enter,
    Escape,
    Backspace,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Space,
    Char(u8),
}

pub enum InputEvent {
    KeyDown(KeyCode, Modifiers),
    PointerMove(i64, i64),
    PointerDown(i64, i64, i32),
    PointerUp(i64, i64, i32),
    Wheel(i64, i64, i64),
}

pub struct HitRegion {
    pub widget_id: i64,
    pub bounds: layout.Rect,
    pub clip: layout.Rect,
    pub z_order: i32,
    pub enabled: bool,
}

impl HitRegion {
    pub fn new(widget_id: i64, bounds: layout.Rect, clip: layout.Rect, z_order: i32) -> HitRegion {
        return HitRegion {
            widget_id: widget_id,
            bounds: bounds,
            clip: clip,
            z_order: z_order,
            enabled: true,
        };
    }
}

pub fn hit_test(regions: [HitRegion]^, x: i64, y: i64) -> Option<i64> {
    var found = false;
    var best_id: i64 = 0;
    var best_z: i32 = -2147483647 - 1;
    var i: i64 = 0;
    while i < regions.len() {
        let reg = regions[i];
        if reg.enabled {
            layout.intersect(reg.bounds, reg.clip) match {
                .ok(effective) => {
                    if layout.contains(effective, x, y) {
                        if !found || reg.z_order >= best_z {
                            found = true;
                            best_id = reg.widget_id;
                            best_z = reg.z_order;
                        }
                    }
                }
                .err(_) => {}
            };
        }
        i += 1;
    }
    if found {
        return Option.Some(best_id);
    }
    return Option.None();
}

pub struct FocusManager {
    order: Vec<i64>,
    focused: Option<i64>,
    changes: i64,
}

impl FocusManager {
    pub fn new() -> FocusManager {
        return FocusManager {
            order: Vec.new(),
            focused: Option.None(),
            changes: 0,
        };
    }

    pub fn len(self^) -> i64 {
        return self.order.len();
    }

    pub fn focused_id(self^) -> Option<i64> {
        return self.focused;
    }

    pub fn change_count(self^) -> i64 {
        return self.changes;
    }

    pub fn is_focused(self^, widget_id: i64) -> bool {
        return self.focused match {
            Option.Some(cur) => cur == widget_id,
            Option.None() => false,
        };
    }

    fn index_of(self^, widget_id: i64) -> i64 {
        var i: i64 = 0;
        while i < self.order.len() {
            if self.order.at(i).* == widget_id {
                return i;
            }
            i += 1;
        }
        return -1;
    }

    // Registers a focusable widget ID in Tab traversal order.
    // Rejects negative widget IDs (`widget_id < 0`) and duplicate IDs.
    pub fn register(self~, widget_id: i64) -> bool {
        if widget_id < 0 {
            return false;
        }
        if self.index_of(widget_id) >= 0 {
            return false;
        }
        self.order.push(widget_id);
        return true;
    }

    pub fn unregister(self~, widget_id: i64) -> bool {
        let idx = self.index_of(widget_id);
        if idx < 0 {
            return false;
        }
        var next: Vec<i64> = Vec.new();
        let count = self.order.len();
        if count > 1 {
            let _ = next.reserve(count - 1);
        }
        var i: i64 = 0;
        while i < count {
            if i != idx {
                next.push(self.order.at(i).*);
            }
            i += 1;
        }
        self.order = next;
        if self.is_focused(widget_id) {
            self.focused = Option.None();
            self.changes += 1;
        }
        return true;
    }

    pub fn clear(self~) {
        self.order.truncate(0);
        let cur = self.focused;
        cur match {
            Option.Some(_) => {
                self.focused = Option.None();
                self.changes += 1;
            }
            Option.None() => {}
        };
    }

    pub fn set_focus(self~, widget_id: i64) -> bool {
        if self.index_of(widget_id) < 0 {
            return false;
        }
        if self.is_focused(widget_id) {
            return false;
        }
        self.focused = Option.Some(widget_id);
        self.changes += 1;
        return true;
    }

    pub fn blur(self~) -> bool {
        let cur = self.focused;
        cur match {
            Option.Some(_) => {
                self.focused = Option.None();
                self.changes += 1;
                return true;
            }
            Option.None() => {
                return false;
            }
        };
    }

    pub fn focus_next(self~) -> Option<i64> {
        let count = self.order.len();
        if count == 0 {
            return Option.None();
        }
        var target_idx: i64 = 0;
        let cur_opt = self.focused;
        cur_opt match {
            Option.Some(cur) => {
                let idx = self.index_of(cur);
                if idx >= 0 {
                    target_idx = (idx + 1) % count;
                }
            }
            Option.None() => {
                target_idx = 0;
            }
        };
        let target_id = self.order.at(target_idx).*;
        let _ = self.set_focus(target_id);
        return self.focused;
    }

    pub fn focus_prev(self~) -> Option<i64> {
        let count = self.order.len();
        if count == 0 {
            return Option.None();
        }
        var target_idx = count - 1;
        let cur_opt = self.focused;
        cur_opt match {
            Option.Some(cur) => {
                let idx = self.index_of(cur);
                if idx >= 0 {
                    target_idx = (idx + count - 1) % count;
                }
            }
            Option.None() => {
                target_idx = count - 1;
            }
        };
        let target_id = self.order.at(target_idx).*;
        let _ = self.set_focus(target_id);
        return self.focused;
    }

    pub fn handle_key(self~, key: KeyCode, mods: Modifiers) -> bool {
        key match {
            KeyCode.Tab() => {
                if mods.shift {
                    let _ = self.focus_prev();
                } else {
                    let _ = self.focus_next();
                }
                return true;
            }
            _ => {
                return false;
            }
        };
    }
}

