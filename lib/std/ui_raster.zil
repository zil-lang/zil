import std.string
import std.ui_layout as layout

pub struct Color { pub r:u8; pub g:u8; pub b:u8; pub a:u8 }
pub enum Error { Invalid, Buffer }
// RGBA bytes, row-major, with an explicit stride. Transparent source-over uses
// premultiplied channels; r/g/b must be <= a. Row padding is never touched.
fn valid_color(color:Color)->bool {return color.r<=color.a && color.g<=color.a && color.b<=color.a}
fn valid_buffer(length:i64,width:i64,height:i64,stride:i64)->bool {
    if width<0 || width>2147483647 || height<0 || height>2147483647 || stride<0{return false}
    let row=width*4
    if stride<row{return false}
    if height==0 || width==0{return true}
    if row>length{return false}
    return height-1==0 || stride<=(length-row)/(height-1)
}
fn channel(source:u8,destination:u8,alpha:u8)->u8 {
    return u8(i32(source)+(i32(destination)*(255-i32(alpha))+127)/255)
}
// Validate all public inputs before mutation. Clip rectangles to the surface;
// an empty intersection succeeds without touching any pixel or padding byte.
pub fn fill(data:[u8]~,width:i64,height:i64,stride:i64,rect:layout.Rect,color:Color,blend:bool)->void!Error {
    if !layout.valid(rect) || !valid_color(color){return Error.Invalid}
    if !valid_buffer(data.len(),width,height,stride){return Error.Buffer}
    var left=rect.x;var top=rect.y
    var right=rect.x+rect.width;var bottom=rect.y+rect.height
    if left<0{left=0};if top<0{top=0}
    if right>width{right=width};if bottom>height{bottom=height}
    if left>=right || top>=bottom{return ()}
    // Blending requires a valid premultiplied destination. Check the complete
    // affected region first so malformed input never leaves a partial drawing.
    if blend {
        var y=top
        while y<bottom {
            var x=left
            while x<right {
                let at=y*stride+x*4;let a=data[at+3]
                if data[at]>a || data[at+1]>a || data[at+2]>a{return Error.Invalid}
                x+=1
            }
            y+=1
        }
    }
    var y=top
    while y<bottom {
        var x=left
        while x<right {
            let at=y*stride+x*4
            if blend {
                data[at]=channel(color.r,data[at],color.a)
                data[at+1]=channel(color.g,data[at+1],color.a)
                data[at+2]=channel(color.b,data[at+2],color.a)
                data[at+3]=channel(color.a,data[at+3],color.a)
            } else {
                data[at]=color.r;data[at+1]=color.g;data[at+2]=color.b;data[at+3]=color.a
            }
            x+=1
        }
        y+=1
    }
    return ()
}

impl Color {
    pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        return Color { r: r, g: g, b: b, a: a }
    }

    pub fn rgb(r: u8, g: u8, b: u8) -> Color {
        return Color { r: r, g: g, b: b, a: 255u8 }
    }

    pub fn transparent() -> Color {
        return Color { r: 0u8, g: 0u8, b: 0u8, a: 0u8 }
    }

    pub fn eq(self^, other: Color) -> bool {
        return self.r == other.r && self.g == other.g && self.b == other.b && self.a == other.a
    }
}

fn mix_byte(state: u64, byte: u8) -> u64 {
    let x = state |^ u64(byte)
    let rot = (x << 7u64) | (x >> 57u64)
    return (rot |^ (rot >> 13u64)) |^ 2654435761u64
}

pub fn buffer_checksum(data: [u8]^, width: i64, height: i64, stride: i64) -> u64!Error {
    if !valid_buffer(data.len(), width, height, stride) {
        return Error.Buffer
    }
    var h: u64 = 14695981039346656037u64
    var y: i64 = 0
    while y < height {
        var x: i64 = 0
        while x < width {
            let at = y * stride + x * 4
            h = mix_byte(h, data[at])
            h = mix_byte(h, data[at + 1])
            h = mix_byte(h, data[at + 2])
            h = mix_byte(h, data[at + 3])
            x += 1
        }
        y += 1
    }
    return h
}

pub struct Surface {
    pub width: i64;
    pub height: i64;
    pub stride: i64;
    pub pixels: Vec<u8>;
}

impl Surface {
    pub fn new(width: i64, height: i64) -> Surface!Error {
        if width < 0 || width > 2147483647 || height < 0 || height > 2147483647 {
            return Error.Invalid
        }
        let stride = width * 4
        if height > 0 && stride > 2147483647 / height {
            return Error.Buffer
        }
        let total = stride * height
        var pixels: Vec<u8> = Vec.new()
        if total > 0 {
            if !pixels.reserve(total) {
                return Error.Buffer
            }
            var i: i64 = 0
            while i < total {
                pixels.push(0u8)
                i += 1
            }
        }
        return Surface {
            width: width,
            height: height,
            stride: stride,
            pixels: pixels,
        }
    }

    pub fn bounds(self^) -> layout.Rect {
        return layout.Rect { x: 0, y: 0, width: self.width, height: self.height }
    }

    pub fn clear(self~, color: Color) -> void!Error {
        let full = layout.Rect { x: 0, y: 0, width: self.width, height: self.height }
        return fill(self.pixels.as_mut_slice(), self.width, self.height, self.stride, full, color, false)
    }

    pub fn pixel(self^, x: i64, y: i64) -> Color!Error {
        if x < 0 || x >= self.width || y < 0 || y >= self.height {
            return Error.Invalid
        }
        let at = y * self.stride + x * 4
        let slice = self.pixels.as_slice()
        return Color {
            r: slice[at],
            g: slice[at + 1],
            b: slice[at + 2],
            a: slice[at + 3],
        }
    }

    pub fn checksum(self^) -> u64 {
        buffer_checksum(self.pixels.as_slice(), self.width, self.height, self.stride) match {
            .ok(h) => { return h }
            .err(_) => { return 0u64 }
        }
    }
}

pub enum PaintCmd {
    FillRect(layout.Rect, Color, bool);
    StrokeRect(layout.Rect, Color, i64, bool);
    DrawText(layout.Rect, string.String, Color);
    PushClip(layout.Rect);
    PopClip;
    FocusRing(layout.Rect, Color, i64);
}

pub struct PaintList {
    commands: Vec<PaintCmd>;
}

impl PaintList {
    pub fn new() -> PaintList {
        return PaintList { commands: Vec.new() }
    }

    pub fn clear(self~) {
        self.commands.truncate(0)
    }

    pub fn len(self^) -> i64 {
        return self.commands.len()
    }

    pub fn is_empty(self^) -> bool {
        return self.commands.len() == 0
    }

    pub fn commands(self^) -> [PaintCmd]^ {
        return self.commands.as_slice()
    }

    pub fn push_cmd(self~, cmd: PaintCmd) {
        self.commands.push(cmd)
    }

    pub fn fill_rect(self~, rect: layout.Rect, color: Color, blend: bool) {
        self.commands.push(PaintCmd.FillRect(rect, color, blend))
    }

    pub fn stroke_rect(self~, rect: layout.Rect, color: Color, thickness: i64, blend: bool) {
        self.commands.push(PaintCmd.StrokeRect(rect, color, thickness, blend))
    }

    pub fn draw_text(self~, rect: layout.Rect, text: string.String, color: Color) {
        self.commands.push(PaintCmd.DrawText(rect, text, color))
    }

    pub fn draw_text_bytes(self~, rect: layout.Rect, bytes: [u8]^, color: Color) {
        string.from_utf8(bytes, 4096) match {
            .ok(s) => { self.commands.push(PaintCmd.DrawText(rect, s, color)) }
            .err(_) => { self.commands.push(PaintCmd.DrawText(rect, string.empty(), color)) }
        }
    }

    pub fn push_clip(self~, rect: layout.Rect) {
        self.commands.push(PaintCmd.PushClip(rect))
    }

    pub fn pop_clip(self~) {
        self.commands.push(PaintCmd.PopClip())
    }

    pub fn focus_ring(self~, rect: layout.Rect, color: Color, thickness: i64) {
        self.commands.push(PaintCmd.FocusRing(rect, color, thickness))
    }
}

fn clip_rect(a: layout.Rect, b: layout.Rect) -> layout.Rect!Error {
    layout.intersect(a, b) match {
        .ok(r) => { return r }
        .err(_) => { return Error.Invalid }
    }
}

fn fill_clipped(
    data: [u8]~,
    width: i64,
    height: i64,
    stride: i64,
    rect: layout.Rect,
    clip: layout.Rect,
    color: Color,
    blend: bool,
) -> void!Error {
    let target = clip_rect(rect, clip)!
    if target.width <= 0 || target.height <= 0 {
        return ()
    }
    return fill(data, width, height, stride, target, color, blend)
}

fn stroke_clipped(
    data: [u8]~,
    width: i64,
    height: i64,
    stride: i64,
    rect: layout.Rect,
    clip: layout.Rect,
    color: Color,
    thickness: i64,
    blend: bool,
) -> void!Error {
    if !layout.valid(rect) || !valid_color(color) || thickness < 0 || thickness > 2147483647 {
        return Error.Invalid
    }
    if thickness == 0 || rect.width <= 0 || rect.height <= 0 {
        return ()
    }
    if thickness * 2 >= rect.width || thickness * 2 >= rect.height {
        return fill_clipped(data, width, height, stride, rect, clip, color, blend)
    }
    let top = layout.Rect { x: rect.x, y: rect.y, width: rect.width, height: thickness }
    let bottom = layout.Rect {
        x: rect.x,
        y: rect.y + rect.height - thickness,
        width: rect.width,
        height: thickness,
    }
    let inner_h = rect.height - thickness * 2
    let left = layout.Rect { x: rect.x, y: rect.y + thickness, width: thickness, height: inner_h }
    let right = layout.Rect {
        x: rect.x + rect.width - thickness,
        y: rect.y + thickness,
        width: thickness,
        height: inner_h,
    }
    fill_clipped(data, width, height, stride, top, clip, color, blend)!
    fill_clipped(data, width, height, stride, bottom, clip, color, blend)!
    fill_clipped(data, width, height, stride, left, clip, color, blend)!
    fill_clipped(data, width, height, stride, right, clip, color, blend)!
    return ()
}

fn draw_text_clipped(
    data: [u8]~,
    width: i64,
    height: i64,
    stride: i64,
    rect: layout.Rect,
    clip: layout.Rect,
    text: [u8]^,
    color: Color,
) -> void!Error {
    if !layout.valid(rect) || !valid_color(color) {
        return Error.Invalid
    }
    let text_clip = clip_rect(rect, clip)!
    if text_clip.width <= 0 || text_clip.height <= 0 {
        return ()
    }
    var idx: i64 = 0
    while idx < text.len() {
        let ch = text[idx]
        let cell_x = rect.x + idx * 6
        if cell_x >= text_clip.x + text_clip.width {
            break
        }
        if ch > 32u8 {
            // Deterministic miniature 4x5 glyph cell driven by character bits,
            // strictly clipped to `intersect(rect, current_clip)`.
            var row: i64 = 0
            while row < 5 {
                let row_y = rect.y + 1 + row
                var col: i64 = 0
                while col < 4 {
                    let bit_index = u32((row * 4 + col) % 7)
                    let pattern = u32(ch) |^ u32(row * 17 + col * 31)
                    if ((pattern >> bit_index) & 1u32) != 0u32 || row == 0 && col == 1 {
                        let px = layout.Rect { x: cell_x + col, y: row_y, width: 1, height: 1 }
                        fill_clipped(data, width, height, stride, px, text_clip, color, true)!
                    }
                    col += 1
                }
                row += 1
            }
        }
        idx += 1
    }
    return ()
}

pub fn rasterize_paint_list_into(
    data: [u8]~,
    width: i64,
    height: i64,
    stride: i64,
    list: PaintList^,
) -> u64!Error {
    if !valid_buffer(data.len(), width, height, stride) {
        return Error.Buffer
    }
    var clip_stack: Vec<layout.Rect> = Vec.new()
    clip_stack.push(layout.Rect { x: 0, y: 0, width: width, height: height })

    var i: i64 = 0
    let count = list.commands.len()
    while i < count {
        let active_clip = clip_stack.at(clip_stack.len() - 1).*
        list.commands.at(i) match {
            PaintCmd.FillRect(rect, color, blend)^ => {
                fill_clipped(data, width, height, stride, rect, active_clip, color, blend)!
            }
            PaintCmd.StrokeRect(rect, color, thickness, blend)^ => {
                stroke_clipped(data, width, height, stride, rect, active_clip, color, thickness, blend)!
            }
            PaintCmd.DrawText(rect, text^, color)^ => {
                draw_text_clipped(data, width, height, stride, rect, active_clip, string.as_bytes(text), color)!
            }
            PaintCmd.PushClip(rect)^ => {
                let next_clip = clip_rect(active_clip, rect)!
                clip_stack.push(next_clip)
            }
            PaintCmd.PopClip()^ => {
                if clip_stack.len() <= 1 {
                    return Error.Invalid
                }
                let _ = clip_stack.pop()
            }
            PaintCmd.FocusRing(rect, color, thickness)^ => {
                let eff_t = if thickness > 0 { thickness } else { 1 }
                stroke_clipped(data, width, height, stride, rect, active_clip, color, eff_t, true)!
            }
        }
        i += 1
    }

    if clip_stack.len() != 1 {
        return Error.Invalid
    }
    return buffer_checksum(data, width, height, stride)
}

pub fn rasterize_paint_list(surface: Surface~, list: PaintList^) -> u64!Error {
    return rasterize_paint_list_into(
        surface.pixels.as_mut_slice(),
        surface.width,
        surface.height,
        surface.stride,
        list,
    )
}

