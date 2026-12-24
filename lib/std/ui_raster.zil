import std.string;
import std.ui_font as font;
import std.ui_layout as layout;

pub struct Color { pub r:u8, pub g:u8, pub b:u8, pub a:u8, }
pub enum Error { Invalid, Buffer, }
// RGBA bytes, row-major, with an explicit stride. Transparent source-over uses
// premultiplied channels; r/g/b must be <= a. Row padding is never touched.
fn valid_color(color:Color)->bool {return color.r<=color.a && color.g<=color.a && color.b<=color.a;}
fn valid_buffer(length:i64,width:i64,height:i64,stride:i64)->bool {
    if width<0 || width>2147483647 || height<0 || height>2147483647 || stride<0{return false;}
    let row=width*4;
    if stride<row{return false;}
    if height==0 || width==0{return true;}
    if row>length{return false;}
    return height-1==0 || stride<=(length-row)/(height-1);
}
fn channel(source:u8,destination:u8,alpha:u8)->u8 {
    return u8(i32(source)+(i32(destination)*(255-i32(alpha))+127)/255);
}
// Validate all public inputs before mutation. Clip rectangles to the surface;
// an empty intersection succeeds without touching any pixel or padding byte.
pub fn fill(data:[u8]~,width:i64,height:i64,stride:i64,rect:layout.Rect,color:Color,blend:bool)->()!Error {
    if !layout.valid(rect) || !valid_color(color){return .err(Error.Invalid);}
    if !valid_buffer(data.len(),width,height,stride){return .err(Error.Buffer);}
    var left=rect.x;var top=rect.y;
    var right=rect.x+rect.width;var bottom=rect.y+rect.height;
    if left<0{left=0;};if top<0{top=0;}
    if right>width{right=width;};if bottom>height{bottom=height;}
    if left>=right || top>=bottom{return ();}
    // Blending requires a valid premultiplied destination. Check the complete
    // affected region first so malformed input never leaves a partial drawing.
    if blend {
        var y=top;
        while y<bottom {
            var x=left;
            while x<right {
                let at=y*stride+x*4;let a=data[at+3];
                if data[at]>a || data[at+1]>a || data[at+2]>a{return .err(Error.Invalid);}
                x+=1;
            }
            y+=1;
        }
    }
    var y=top;
    while y<bottom {
        var x=left;
        while x<right {
            let at=y*stride+x*4;
            if blend {
                data[at]=channel(color.r,data[at],color.a);
                data[at+1]=channel(color.g,data[at+1],color.a);
                data[at+2]=channel(color.b,data[at+2],color.a);
                data[at+3]=channel(color.a,data[at+3],color.a);
            } else {
                data[at]=color.r;data[at+1]=color.g;data[at+2]=color.b;data[at+3]=color.a;
            }
            x+=1;
        }
        y+=1;
    }
    return ();
}

impl Color {
    pub fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        return Color { r: r, g: g, b: b, a: a };
    }

    pub fn rgb(r: u8, g: u8, b: u8) -> Color {
        return Color { r: r, g: g, b: b, a: 255u8 };
    }

    pub fn transparent() -> Color {
        return Color { r: 0u8, g: 0u8, b: 0u8, a: 0u8 };
    }

    pub fn eq(self^, other: Color) -> bool {
        return self.r == other.r && self.g == other.g && self.b == other.b && self.a == other.a;
    }
}

fn mix_byte(state: u64, byte: u8) -> u64 {
    let x = state |^ u64(byte);
    let rot = (x << 7u64) | (x >> 57u64);
    return (rot |^ (rot >> 13u64)) |^ 2654435761u64;
}

pub fn buffer_checksum(data: [u8]^, width: i64, height: i64, stride: i64) -> u64!Error {
    if !valid_buffer(data.len(), width, height, stride) {
        return .err(Error.Buffer);
    }
    var h: u64 = 14695981039346656037u64;
    var y: i64 = 0;
    while y < height {
        var x: i64 = 0;
        while x < width {
            let at = y * stride + x * 4;
            h = mix_byte(h, data[at]);
            h = mix_byte(h, data[at + 1]);
            h = mix_byte(h, data[at + 2]);
            h = mix_byte(h, data[at + 3]);
            x += 1;
        }
        y += 1;
    }
    return h;
}

pub struct Surface {
    pub width: i64,
    pub height: i64,
    pub stride: i64,
    pub pixels: Vec<u8>,
}

impl Surface {
    pub fn new(width: i64, height: i64) -> Surface!Error {
        if width < 0 || width > 2147483647 || height < 0 || height > 2147483647 {
            return .err(Error.Invalid);
        }
        let stride = width * 4;
        if height > 0 && stride > 2147483647 / height {
            return .err(Error.Buffer);
        }
        let total = stride * height;
        var pixels: Vec<u8> = Vec.new();
        if total > 0 {
            if !pixels.reserve(total) {
                return .err(Error.Buffer);
            }
            var i: i64 = 0;
            while i < total {
                pixels.push(0u8);
                i += 1;
            }
        }
        return Surface {
            width: width,
            height: height,
            stride: stride,
            pixels: pixels,
        };
    }

    pub fn bounds(self^) -> layout.Rect {
        return layout.Rect { x: 0, y: 0, width: self.width, height: self.height };
    }

    pub fn clear(self~, color: Color) -> ()!Error {
        let full = layout.Rect { x: 0, y: 0, width: self.width, height: self.height };
        return fill(self.pixels.as_mut_slice(), self.width, self.height, self.stride, full, color, false);
    }

    pub fn pixel(self^, x: i64, y: i64) -> Color!Error {
        if x < 0 || x >= self.width || y < 0 || y >= self.height {
            return .err(Error.Invalid);
        }
        let at = y * self.stride + x * 4;
        let slice = self.pixels.as_slice();
        return Color {
            r: slice[at],
            g: slice[at + 1],
            b: slice[at + 2],
            a: slice[at + 3],
        };
    }

    pub fn checksum(self^) -> u64 {
        buffer_checksum(self.pixels.as_slice(), self.width, self.height, self.stride) match {
            .ok(h) => { return h; }
            .err(_) => { return 0u64; }
        };
    }
}

pub enum PaintCmd {
    FillRect(layout.Rect, Color, bool),
    StrokeRect(layout.Rect, Color, i64, bool),
    DrawText(layout.Rect, string.String, Color),
    PushClip(layout.Rect),
    PopClip,
    FocusRing(layout.Rect, Color, i64),
}

pub struct PaintList {
    commands: Vec<PaintCmd>,
}

impl PaintList {
    pub fn new() -> PaintList {
        return PaintList { commands: Vec.new() };
    }

    pub fn clear(self~) {
        self.commands.truncate(0);
    }

    pub fn len(self^) -> i64 {
        return self.commands.len();
    }

    pub fn is_empty(self^) -> bool {
        return self.commands.len() == 0;
    }

    pub fn commands(self^) -> [PaintCmd]^ {
        return self.commands.as_slice();
    }

    pub fn push_cmd(self~, cmd: PaintCmd) {
        self.commands.push(cmd);
    }

    pub fn fill_rect(self~, rect: layout.Rect, color: Color, blend: bool) {
        self.commands.push(PaintCmd.FillRect(rect, color, blend));
    }

    pub fn stroke_rect(self~, rect: layout.Rect, color: Color, thickness: i64, blend: bool) {
        self.commands.push(PaintCmd.StrokeRect(rect, color, thickness, blend));
    }

    pub fn draw_text(self~, rect: layout.Rect, text: string.String, color: Color) {
        self.commands.push(PaintCmd.DrawText(rect, text, color));
    }

    pub fn draw_text_bytes(self~, rect: layout.Rect, bytes: [u8]^, color: Color) {
        string.from_utf8(bytes, 4096) match {
            .ok(s) => { self.commands.push(PaintCmd.DrawText(rect, s, color)) }
            .err(_) => { self.commands.push(PaintCmd.DrawText(rect, string.empty(), color)) }
        };
    }

    pub fn push_clip(self~, rect: layout.Rect) {
        self.commands.push(PaintCmd.PushClip(rect));
    }

    pub fn pop_clip(self~) {
        self.commands.push(PaintCmd.PopClip());
    }

    pub fn focus_ring(self~, rect: layout.Rect, color: Color, thickness: i64) {
        self.commands.push(PaintCmd.FocusRing(rect, color, thickness));
    }
}

fn clip_rect(a: layout.Rect, b: layout.Rect) -> layout.Rect!Error {
    layout.intersect(a, b) match {
        .ok(r) => { return r; }
        .err(_) => { return .err(Error.Invalid); }
    };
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
) -> ()!Error {
    let target = clip_rect(rect, clip)!;
    if target.width <= 0 || target.height <= 0 {
        return ();
    }
    return fill(data, width, height, stride, target, color, blend);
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
) -> ()!Error {
    if !layout.valid(rect) || !valid_color(color) || thickness < 0 || thickness > 2147483647 {
        return .err(Error.Invalid);
    }
    if thickness == 0 || rect.width <= 0 || rect.height <= 0 {
        return ();
    }
    if thickness * 2 >= rect.width || thickness * 2 >= rect.height {
        return fill_clipped(data, width, height, stride, rect, clip, color, blend);
    }
    let top = layout.Rect { x: rect.x, y: rect.y, width: rect.width, height: thickness };
    let bottom = layout.Rect {
        x: rect.x,
        y: rect.y + rect.height - thickness,
        width: rect.width,
        height: thickness,
    };
    let inner_h = rect.height - thickness * 2;
    let left = layout.Rect { x: rect.x, y: rect.y + thickness, width: thickness, height: inner_h };
    let right = layout.Rect {
        x: rect.x + rect.width - thickness,
        y: rect.y + thickness,
        width: thickness,
        height: inner_h,
    };
    fill_clipped(data, width, height, stride, top, clip, color, blend)!;
    fill_clipped(data, width, height, stride, bottom, clip, color, blend)!;
    fill_clipped(data, width, height, stride, left, clip, color, blend)!;
    fill_clipped(data, width, height, stride, right, clip, color, blend)!;
    return ();
}

fn draw_text_into(
    data: [u8]~,
    width: i64,
    height: i64,
    stride: i64,
    x: i64,
    y: i64,
    text: [u8]^,
    color: Color,
    clip: layout.Rect,
    scale: i64,
) -> ()!Error {
    if !layout.valid(clip) || !valid_color(color) {
        return .err(Error.Invalid);
    }
    if !valid_buffer(data.len(), width, height, stride) {
        return .err(Error.Buffer);
    }
    let surface_bounds = layout.Rect { x: 0, y: 0, width: width, height: height };
    let eff_clip = clip_rect(clip, surface_bounds)!;
    if eff_clip.width <= 0 || eff_clip.height <= 0 {
        return ();
    }
    let s = if scale > 1 { scale } else { 1 };
    let adv = font.glyph_advance(s);
    let gw = font.glyph_width() * s;
    let gh = font.glyph_height() * s;
    let clip_right = eff_clip.x + eff_clip.width;
    let clip_bottom = eff_clip.y + eff_clip.height;
    if y >= clip_bottom || y + gh <= eff_clip.y {
        return ();
    }
    let opaque = color.a == 255u8;
    var byte_idx: i64 = 0;
    var cell_idx: i64 = 0;
    let text_len = text.len();
    while byte_idx < text_len {
        let next_idx = font.next_utf8_codepoint_end(text, byte_idx);
        let cell_x = x + cell_idx * adv;
        if cell_x >= clip_right {
            break;
        }
        if cell_x + gw > eff_clip.x {
            let glyph_code = if next_idx == byte_idx + 1 { text[byte_idx] } else { 255u8 };
            var row: i64 = 0;
            while row < 7 {
                let row_bits = font.glyph_row_bits(glyph_code, row);
                if row_bits != 0u8 {
                    let py = y + row * s;
                    if py < clip_bottom && py + s > eff_clip.y {
                        var col: i64 = 0;
                        while col < 5 {
                            if font.glyph_pixel(glyph_code, col, row) {
                                var x0 = cell_x + col * s;
                                var y0 = py;
                                var x1 = x0 + s;
                                var y1 = y0 + s;
                                if x0 < eff_clip.x { x0 = eff_clip.x; }
                                if y0 < eff_clip.y { y0 = eff_clip.y; }
                                if x1 > clip_right { x1 = clip_right; }
                                if y1 > clip_bottom { y1 = clip_bottom; }
                                if x0 < x1 && y0 < y1 {
                                    if opaque {
                                        var yy = y0;
                                        while yy < y1 {
                                            var xx = x0;
                                            while xx < x1 {
                                                let at = yy * stride + xx * 4;
                                                data[at] = color.r;
                                                data[at + 1] = color.g;
                                                data[at + 2] = color.b;
                                                data[at + 3] = 255u8;
                                                xx += 1;
                                            }
                                            yy += 1;
                                        }
                                    } else {
                                        let px = layout.Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 };
                                        fill(data, width, height, stride, px, color, true)!;
                                    }
                                }
                            }
                            col += 1;
                        }
                    }
                }
                row += 1;
            }
        }
        byte_idx = next_idx;
        cell_idx += 1;
    }
    return ();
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
) -> ()!Error {
    if !layout.valid(rect) || !valid_color(color) {
        return .err(Error.Invalid);
    }
    let text_clip = clip_rect(rect, clip)!;
    if text_clip.width <= 0 || text_clip.height <= 0 {
        return ();
    }
    return draw_text_into(data, width, height, stride, rect.x, rect.y, text, color, text_clip, 1);
}

pub fn draw_text_scaled(
    surface: Surface~,
    x: i64,
    y: i64,
    text: [u8]^,
    color: Color,
    clip: layout.Rect,
    scale: i64,
) -> ()!Error {
    return draw_text_into(
        surface.pixels.as_mut_slice(),
        surface.width,
        surface.height,
        surface.stride,
        x,
        y,
        text,
        color,
        clip,
        scale,
    );
}

pub fn rasterize_paint_list_into(
    data: [u8]~,
    width: i64,
    height: i64,
    stride: i64,
    list: PaintList^,
) -> u64!Error {
    if !valid_buffer(data.len(), width, height, stride) {
        return .err(Error.Buffer);
    }
    var clip_stack: Vec<layout.Rect> = Vec.new();
    clip_stack.push(layout.Rect { x: 0, y: 0, width: width, height: height });

    var i: i64 = 0;
    let count = list.commands.len();
    while i < count {
        let active_clip = clip_stack.at(clip_stack.len() - 1).*;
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
                let next_clip = clip_rect(active_clip, rect)!;
                clip_stack.push(next_clip)
            }
            PaintCmd.PopClip()^ => {
                if clip_stack.len() <= 1 {
                    return .err(Error.Invalid);
                }
                let _ = clip_stack.pop();
            }
            PaintCmd.FocusRing(rect, color, thickness)^ => {
                let eff_t = if thickness > 0 { thickness } else { 1 };
                stroke_clipped(data, width, height, stride, rect, active_clip, color, eff_t, true)!
            }
        };
        i += 1;
    }

    if clip_stack.len() != 1 {
        return .err(Error.Invalid);
    }
    return buffer_checksum(data, width, height, stride);
}

pub fn rasterize_paint_list(surface: Surface~, list: PaintList^) -> u64!Error {
    return rasterize_paint_list_into(
        surface.pixels.as_mut_slice(),
        surface.width,
        surface.height,
        surface.stride,
        list,
    );
}

pub fn rasterize_dirty_into(
    data: [u8]~,
    width: i64,
    height: i64,
    stride: i64,
    cmds: [PaintCmd]^,
    dirty_rect: layout.Rect,
) -> i64!Error {
    if !valid_buffer(data.len(), width, height, stride) {
        return .err(Error.Buffer);
    }
    let surface_bounds = layout.Rect { x: 0, y: 0, width: width, height: height };
    let root_clip = clip_rect(surface_bounds, dirty_rect)!;
    var clip_stack: Vec<layout.Rect> = Vec.new();
    clip_stack.push(root_clip);

    var executed: i64 = 0;
    var i: i64 = 0;
    let count = cmds.len();
    while i < count {
        let active_clip = clip_stack.at(clip_stack.len() - 1).*;
        cmds[i]^ match {
            PaintCmd.FillRect(rect, color, blend)^ => {
                let eff = clip_rect(rect, active_clip)!;
                if eff.width > 0 && eff.height > 0 {
                    fill(data, width, height, stride, eff, color, blend)!;
                    executed += 1;
                }
            }
            PaintCmd.StrokeRect(rect, color, thickness, blend)^ => {
                let eff = clip_rect(rect, active_clip)!;
                if eff.width > 0 && eff.height > 0 {
                    stroke_clipped(data, width, height, stride, rect, active_clip, color, thickness, blend)!;
                    executed += 1;
                }
            }
            PaintCmd.DrawText(rect, text^, color)^ => {
                let eff = clip_rect(rect, active_clip)!;
                if eff.width > 0 && eff.height > 0 {
                    draw_text_clipped(data, width, height, stride, rect, active_clip, string.as_bytes(text), color)!;
                    executed += 1;
                }
            }
            PaintCmd.PushClip(rect)^ => {
                let next_clip = clip_rect(active_clip, rect)!;
                clip_stack.push(next_clip)
            }
            PaintCmd.PopClip()^ => {
                if clip_stack.len() <= 1 {
                    return .err(Error.Invalid);
                }
                let _ = clip_stack.pop();
            }
            PaintCmd.FocusRing(rect, color, thickness)^ => {
                let eff = clip_rect(rect, active_clip)!;
                if eff.width > 0 && eff.height > 0 {
                    let eff_t = if thickness > 0 { thickness } else { 1 };
                    stroke_clipped(data, width, height, stride, rect, active_clip, color, eff_t, true)!;
                    executed += 1;
                }
            }
        };
        i += 1;
    }

    if clip_stack.len() != 1 {
        return .err(Error.Invalid);
    }
    return executed;
}

pub fn rasterize_dirty(
    surface: Surface~,
    cmds: [PaintCmd]^,
    dirty_rect: layout.Rect,
) -> i64!Error {
    return rasterize_dirty_into(
        surface.pixels.as_mut_slice(),
        surface.width,
        surface.height,
        surface.stride,
        cmds,
        dirty_rect,
    );
}

pub fn rasterize_paint_list_no_checksum(surface: Surface~, list: PaintList^) -> i64!Error {
    let full = surface.bounds();
    return rasterize_dirty(surface, list.commands(), full);
}



