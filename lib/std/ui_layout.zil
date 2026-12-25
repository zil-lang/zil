// Pixel geometry is bounded to signed 32-bit positions and nonnegative 31-bit
// extents. Intermediate arithmetic uses i64, including exclusive right/bottom.
pub struct Rect { pub x:i64, pub y:i64, pub width:i64, pub height:i64, }
pub struct Track { pub min:i64, pub max:i64, pub flex:bool, }
pub enum Error { Invalid, Space, Output, }
fn smaller(a:i64,b:i64)->i64 { if a<b{return a;};return b; }
fn larger(a:i64,b:i64)->i64 { if a>b{return a;};return b; }
pub fn valid(rect:Rect)->bool {
    return rect.x>=-2147483648 && rect.x<=2147483647 && rect.y>=-2147483648 && rect.y<=2147483647 && rect.width>=0 && rect.width<=2147483647 && rect.height>=0 && rect.height<=2147483647 && rect.x+rect.width<=2147483647 && rect.y+rect.height<=2147483647;
}
pub fn contains(rect:Rect,x:i64,y:i64)->bool {
    return valid(rect) && x>=rect.x && x<rect.x+rect.width && y>=rect.y && y<rect.y+rect.height;
}
pub fn intersect(a:Rect,b:Rect)->Rect!Error {
    if !valid(a) || !valid(b){return .err(Error.Invalid);}
    let x=larger(a.x,b.x);let y=larger(a.y,b.y);
    let right=smaller(a.x+a.width,b.x+b.width);
    let bottom=smaller(a.y+a.height,b.y+b.height);
    return Rect{x:x,y:y,width:larger(0,right-x),height:larger(0,bottom-y)};
}
// Sum of flexible growth at one water level. Stop at the caller's limit before
// addition; all values are nonnegative and the subtraction is safe.
fn growth(tracks:[Track]^,level:i64,limit:i64)->i64 {
    var total:i64=0;var i:i64=0;
    while i<tracks.len(){
        let track=tracks[i];
        if track.flex {
            let amount=smaller(track.max-track.min,level);
            if amount>limit-total{return limit+1;}
            total+=amount;
        }
        i+=1;
    }
    return total;
}
fn arrange(bounds:Rect,tracks:[Track]^,gap:i64,output:[Rect]~,vertical:bool)->()!Error {
    if !valid(bounds) || gap<0 || gap>2147483647{return .err(Error.Invalid);}
    if output.len()!=tracks.len(){return .err(Error.Output);}
    let count=tracks.len();
    if count==0{return ();}
    var available=bounds.width;
    if vertical{available=bounds.height;}
    if count>1 {
        if gap>available/(count-1){return .err(Error.Space);}
        available-=(count-1)*gap;
    }
    var minimum:i64=0;var flex_count:i64=0;var single_flex_cap:i64=0;var i:i64=0;
    while i<count {
        let track=tracks[i];
        if track.min<0 || track.max<track.min || track.max>2147483647{return .err(Error.Invalid);}
        if track.min>available-minimum{return .err(Error.Space);}
        if track.flex { flex_count+=1; single_flex_cap=track.max-track.min; }
        minimum+=track.min;i+=1;
    }
    let spare=available-minimum;
    var low:i64=0;var remaining:i64=0;
    if flex_count==1 {
        low=smaller(single_flex_cap,spare);
    } else if flex_count>1 {
        var high=spare;
        while low<high {
            let mid=low+(high-low+1)/2;
            if growth(tracks,mid,spare)<=spare{low=mid;}else{high=mid-1;}
        }
        remaining=spare-growth(tracks,low,spare);
    }
    var offset:i64=0;i=0;
    while i<count {
        let track=tracks[i];var extent=track.min;
        if track.flex {
            extent+=smaller(track.max-track.min,low);
            if remaining>0 && extent<track.max{extent+=1;remaining-=1;}
        }
        if vertical {output[i]=Rect{x:bounds.x,y:bounds.y+offset,width:bounds.width,height:extent};}
        else {output[i]=Rect{x:bounds.x+offset,y:bounds.y,width:extent,height:bounds.height};}
        offset+=extent;
        if i<count-1{offset+=gap;}
        i+=1;
    }
    return ();
}
pub fn row(bounds:Rect,tracks:[Track]^,gap:i64,output:[Rect]~)->()!Error {return arrange(bounds,tracks,gap,output,false);}
pub fn column(bounds:Rect,tracks:[Track]^,gap:i64,output:[Rect]~)->()!Error {return arrange(bounds,tracks,gap,output,true);}

fn clamp_i64(value: i64, lo: i64, hi: i64) -> i64 {
    if value < lo { return lo; }
    if value > hi { return hi; }
    return value;
}

fn i64_max() -> i64 {
    return 9223372036854775807;
}

fn sat_add_i64(a: i64, b: i64) -> i64 {
    let max_v = i64_max();
    if b > 0 && a > max_v - b {
        return max_v;
    }
    let min_v = -9223372036854775807 - 1;
    if b < 0 && a < min_v - b {
        return min_v;
    }
    return a + b;
}

// Exact overflow-free floor((a * b) / denom) for nonnegative i64 inputs,
// saturated to i64::MAX if the true quotient exceeds i64::MAX.
fn mul_div_nonneg_i64(a: i64, b: i64, denom: i64) -> i64 {
    if a <= 0 || b <= 0 || denom <= 0 {
        return 0;
    }
    let ua = u64(a);
    let ub = u64(b);
    let ud = u64(denom);
    let max_u64 = 18446744073709551615u64;
    let max_i64_u = 9223372036854775807u64;

    if ua <= max_u64 / ub {
        let q = (ua * ub) / ud;
        if q >= max_i64_u {
            return i64_max();
        }
        return i64(q);
    }

    // Exact 128-bit product (hi * 2^64 + lo) = ua * ub.
    // Since ua, ub < 2^63, hi < 2^62 and no intermediate sum overflows u64.
    let mask32 = 4294967295u64;
    let a_lo = ua & mask32;
    let a_hi = ua >> 32u64;
    let b_lo = ub & mask32;
    let b_hi = ub >> 32u64;

    let p0 = a_lo * b_lo;
    let p1 = a_lo * b_hi;
    let p2 = a_hi * b_lo;
    let p3 = a_hi * b_hi;

    let mid_lo = (p0 >> 32u64) + (p1 & mask32) + (p2 & mask32);
    let lo = (p0 & mask32) | ((mid_lo & mask32) << 32u64);
    let hi = p3 + (p1 >> 32u64) + (p2 >> 32u64) + (mid_lo >> 32u64);

    // If hi >= ud, quotient >= 2^64 > i64::MAX.
    if hi >= ud {
        return i64_max();
    }

    // Restoring binary long division of (hi * 2^64 + lo) by ud.
    // Invariant: rem < ud < 2^63, so (rem << 1) | bit < 2^64 (never overflows).
    var rem = hi;
    var quot = 0u64;
    var bit: i64 = 63;
    while bit >= 0 {
        let next_bit = (lo >> u64(bit)) & 1u64;
        rem = (rem << 1u64) | next_bit;
        quot = quot << 1u64;
        if rem >= ud {
            rem -= ud;
            quot = quot | 1u64;
        }
        bit -= 1;
    }

    if quot >= max_i64_u {
        return i64_max();
    }
    return i64(quot);
}

pub struct Insets {
    pub top: i64,
    pub right: i64,
    pub bottom: i64,
    pub left: i64,
}

impl Insets {
    pub fn zero() -> Insets {
        return Insets { top: 0, right: 0, bottom: 0, left: 0 };
    }

    pub fn all(value: i64) -> Insets {
        return Insets { top: value, right: value, bottom: value, left: value };
    }

    pub fn symmetric(horizontal: i64, vertical: i64) -> Insets {
        return Insets { top: vertical, right: horizontal, bottom: vertical, left: horizontal };
    }

    pub fn new(top: i64, right: i64, bottom: i64, left: i64) -> Insets {
        return Insets { top: top, right: right, bottom: bottom, left: left };
    }

    pub fn is_valid(self^) -> bool {
        return self.top >= 0 && self.top <= 2147483647 && self.right >= 0 && self.right <= 2147483647 && self.bottom >= 0 && self.bottom <= 2147483647 && self.left >= 0 && self.left <= 2147483647;
    }
}

pub enum Align { Start, Center, End, Stretch, }
pub enum FlexAxis { Row, Column, }

pub struct FlexItem {
    pub min: i64,
    pub max: i64,
    pub grow: i64,
    pub basis: i64,
    pub cross_size: i64,
}

impl FlexItem {
    pub fn fixed(size: i64) -> FlexItem {
        return FlexItem { min: size, max: size, grow: 0, basis: size, cross_size: 0 };
    }

    pub fn fixed_with_cross(size: i64, cross_size: i64) -> FlexItem {
        return FlexItem { min: size, max: size, grow: 0, basis: size, cross_size: cross_size };
    }

    pub fn flexible(min: i64, max: i64, grow: i64, basis: i64) -> FlexItem {
        return FlexItem { min: min, max: max, grow: grow, basis: basis, cross_size: 0 };
    }

    pub fn with_cross(self, cross_size: i64) -> FlexItem {
        return FlexItem {
            min: self.min,
            max: self.max,
            grow: self.grow,
            basis: self.basis,
            cross_size: cross_size,
        };
    }
}

impl Rect {
    pub fn empty() -> Rect {
        return Rect { x: 0, y: 0, width: 0, height: 0 };
    }

    pub fn new(x: i64, y: i64, width: i64, height: i64) -> Rect {
        return Rect { x: x, y: y, width: width, height: height };
    }

    pub fn is_valid(self^) -> bool {
        return valid(self.*);
    }

    pub fn is_empty(self^) -> bool {
        return self.width <= 0 || self.height <= 0;
    }

    pub fn right(self^) -> i64 {
        return self.x + self.width;
    }

    pub fn bottom(self^) -> i64 {
        return self.y + self.height;
    }

    pub fn contains(self^, x: i64, y: i64) -> bool {
        return contains(self.*, x, y);
    }

    pub fn intersect(self^, other: Rect) -> Rect!Error {
        return intersect(self.*, other);
    }

    pub fn inset(self^, insets: Insets) -> Rect!Error {
        if !valid(self.*) || !insets.is_valid() {
            return .err(Error.Invalid);
        }
        let h_pad = insets.left + insets.right;
        let v_pad = insets.top + insets.bottom;
        let x = self.x + smaller(insets.left, self.width);
        let y = self.y + smaller(insets.top, self.height);
        let width = larger(0, self.width - h_pad);
        let height = larger(0, self.height - v_pad);
        return Rect { x: x, y: y, width: width, height: height };
    }
}

pub fn layout_flex(
    bounds: Rect,
    axis: FlexAxis,
    items: [FlexItem]^,
    gap: i64,
    main_align: Align,
    cross_align: Align,
    output: [Rect]~,
) -> ()!Error {
    if !valid(bounds) || gap < 0 || gap > 2147483647 {
        return .err(Error.Invalid);
    }
    if output.len() != items.len() {
        return .err(Error.Output);
    }
    let count = items.len();
    if count == 0 {
        return ();
    }
    let is_column = axis match {
        FlexAxis.Row() => false,
        FlexAxis.Column() => true,
    };
    var available = bounds.width;
    var cross_avail = bounds.height;
    if is_column {
        available = bounds.height;
        cross_avail = bounds.width;
    }
    if count > 1 {
        if gap > available / (count - 1) {
            return .err(Error.Space);
        }
        available -= (count - 1) * gap;
    }

    var total_min: i64 = 0;
    var total_base: i64 = 0;
    var sizes: Vec<i64> = Vec.new();
    if !sizes.reserve(count) {
        return .err(Error.Space);
    }
    var i: i64 = 0;
    while i < count {
        let item = items[i];
        if item.min < 0 || item.max < item.min || item.max > 2147483647 || item.grow < 0 || item.grow > 2147483647 || item.basis < 0 || item.basis > 2147483647 || item.cross_size < 0 || item.cross_size > 2147483647 {
            return .err(Error.Invalid);
        }
        if item.min > available - total_min {
            return .err(Error.Space);
        }
        total_min = sat_add_i64(total_min, item.min);
        let raw_base = if item.basis > 0 { item.basis } else { item.min };
        let base = clamp_i64(raw_base, item.min, item.max);
        sizes.push(base);
        total_base = sat_add_i64(total_base, base);
        i += 1;
    }

    if total_base > available {
        let initial_excess = total_base - available;
        var excess = initial_excess;
        let slack = total_base - total_min;
        if slack > 0 {
            i = 0;
            while i < count && excess > 0 {
                let cur = sizes.at(i).*;
                let item_slack = cur - items[i].min;
                if item_slack > 0 {
                    let cut = smaller(excess, smaller(item_slack, mul_div_nonneg_i64(item_slack, initial_excess, slack)));
                    if cut > 0 {
                        sizes.at_mut(i).* = cur - cut;
                        excess -= cut;
                    }
                }
                i += 1;
            }
        }
        i = 0;
        while excess > 0 && i < count {
            let cur = sizes.at(i).*;
            if cur > items[i].min {
                let cut = smaller(cur - items[i].min, excess);
                sizes.at_mut(i).* = cur - cut;
                excess -= cut;
            }
            i += 1;
        }
    } else if total_base < available {
        var spare = available - total_base;
        while spare > 0 {
            var grow_sum: i64 = 0;
            i = 0;
            while i < count {
                let item = items[i];
                if item.grow > 0 && sizes.at(i).* < item.max {
                    grow_sum = sat_add_i64(grow_sum, item.grow);
                }
                i += 1;
            }
            if grow_sum == 0 {
                break;
            }
            var distributed: i64 = 0;
            var any_capped = false;
            i = 0;
            while i < count {
                let item = items[i];
                let cur = sizes.at(i).*;
                if item.grow > 0 && cur < item.max {
                    let room = item.max - cur;
                    let share = mul_div_nonneg_i64(spare, item.grow, grow_sum);
                    let add = smaller(room, share);
                    if add > 0 {
                        sizes.at_mut(i).* = cur + add;
                        distributed += add;
                        if cur + add == item.max {
                            any_capped = true;
                        }
                    }
                }
                i += 1;
            }
            spare -= distributed;
            if distributed == 0 || (!any_capped && spare > 0) {
                i = 0;
                while i < count && spare > 0 {
                    let item = items[i];
                    let cur = sizes.at(i).*;
                    if item.grow > 0 && cur < item.max {
                        sizes.at_mut(i).* = cur + 1;
                        spare -= 1;
                    }
                    i += 1;
                }
                if distributed == 0 {
                    break;
                }
            }
        }
    }

    var total_used: i64 = 0;
    i = 0;
    while i < count {
        total_used = sat_add_i64(total_used, sizes.at(i).*);
        i += 1;
    }
    let leftover = larger(0, available - total_used);
    let start_offset = main_align match {
        Align.Start() => 0,
        Align.Stretch() => 0,
        Align.Center() => leftover / 2,
        Align.End() => leftover,
    };

    var offset = start_offset;
    i = 0;
    while i < count {
        let item = items[i];
        let extent = sizes.at(i).*;
        var c_ext = cross_avail;
        var c_off: i64 = 0;
        cross_align match {
            Align.Stretch() => {
                c_ext = cross_avail;
                c_off = 0;
            }
            Align.Start() => {
                if item.cross_size > 0 && item.cross_size < cross_avail {
                    c_ext = item.cross_size;
                }
                c_off = 0;
            }
            Align.Center() => {
                if item.cross_size > 0 && item.cross_size < cross_avail {
                    c_ext = item.cross_size;
                }
                c_off = (cross_avail - c_ext) / 2;
            }
            Align.End() => {
                if item.cross_size > 0 && item.cross_size < cross_avail {
                    c_ext = item.cross_size;
                }
                c_off = cross_avail - c_ext;
            }
        };
        if is_column {
            output[i] = Rect {
                x: bounds.x + c_off,
                y: bounds.y + offset,
                width: c_ext,
                height: extent,
            };
        } else {
            output[i] = Rect {
                x: bounds.x + offset,
                y: bounds.y + c_off,
                width: extent,
                height: c_ext,
            };
        }
        offset += extent;
        if i < count - 1 {
            offset += gap;
        }
        i += 1;
    }
    return ();
}

pub struct ScrollViewport {
    pub viewport: Rect,
    pub content_height: i64,
    pub scroll_y: i64,
    pub max_scroll_y: i64,
}

impl ScrollViewport {
    pub fn new(viewport: Rect, content_height: i64, scroll_y: i64) -> ScrollViewport!Error {
        if !valid(viewport) || content_height < 0 {
            return .err(Error.Invalid);
        }
        let max_scroll = larger(0, content_height - viewport.height);
        let clamped = clamp_i64(scroll_y, 0, max_scroll);
        return ScrollViewport {
            viewport: viewport,
            content_height: content_height,
            scroll_y: clamped,
            max_scroll_y: max_scroll,
        };
    }

    pub fn scroll_to(self~, y: i64) -> i64 {
        self.scroll_y = clamp_i64(y, 0, self.max_scroll_y);
        return self.scroll_y;
    }

    pub fn scroll_by(self~, delta_y: i64) -> i64 {
        let next = sat_add_i64(self.scroll_y, delta_y);
        return self.scroll_to(next);
    }

    pub fn visible_range(self^, row_height: i64, total_items: i64) -> (i64, i64) {
        if row_height <= 0 || total_items <= 0 || self.viewport.height <= 0 {
            return (0, 0);
        }
        let first = clamp_i64(self.scroll_y / row_height, 0, total_items);
        let end_px = sat_add_i64(self.scroll_y, self.viewport.height);
        let end_ceil = sat_add_i64(end_px, row_height - 1);
        let last = clamp_i64(end_ceil / row_height, first, total_items);
        return (first, last);
    }

    pub fn item_rect(self^, index: i64, row_height: i64) -> Rect {
        return Rect {
            x: self.viewport.x,
            y: self.viewport.y + index * row_height - self.scroll_y,
            width: self.viewport.width,
            height: row_height,
        };
    }
}

pub fn compute_scrollbar_thumb(
    track: Rect,
    viewport_extent: i64,
    content_extent: i64,
    scroll_offset: i64,
    min_thumb: i64,
) -> Rect!Error {
    if !valid(track) || viewport_extent < 0 || content_extent < 0 || min_thumb < 0 {
        return .err(Error.Invalid);
    }
    if content_extent <= viewport_extent || track.height <= 0 || viewport_extent == 0 {
        return track;
    }
    let max_scroll = content_extent - viewport_extent;
    let clamped = clamp_i64(scroll_offset, 0, max_scroll);
    let raw_h = mul_div_nonneg_i64(track.height, viewport_extent, content_extent);
    let eff_min = smaller(min_thumb, track.height);
    let thumb_h = clamp_i64(raw_h, eff_min, track.height);
    let travel = track.height - thumb_h;
    let thumb_offset = mul_div_nonneg_i64(travel, clamped, max_scroll);
    return Rect {
        x: track.x,
        y: track.y + thumb_offset,
        width: track.width,
        height: thumb_h,
    };
}

