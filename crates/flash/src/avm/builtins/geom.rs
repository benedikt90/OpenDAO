//! The flash.geom classes, Date, TextFormat and ColorTransform.
//!
//! Date works in UTC: there is no time zone database without extra dependencies.

use std::time::{SystemTime, UNIX_EPOCH};

use super::arg;
use crate::avm::object::{Kind, ObjectId, DONT_ENUM};
use crate::avm::value::Value;
use crate::avm::{Error, Vm};

/// A numeric argument, with a default for missing or undefined ones.
fn number_arg(vm: &mut Vm, args: &[Value], i: usize, default: f64) -> Result<f64, Error> {
    let v = arg(args, i);
    if v.is_undefined() {
        return Ok(default);
    }
    vm.to_number(&v)
}

/// A numeric property. Missing properties and null objects read as 0.
fn num(vm: &mut Vm, object: Option<ObjectId>, name: &str) -> Result<f64, Error> {
    let Some(o) = object else {
        return Ok(0.0);
    };
    let v = vm.get_member(o, name)?;
    if v.is_undefined() {
        return Ok(0.0);
    }
    vm.to_number(&v)
}

/// Write a numeric property. Does nothing for null objects.
fn put(vm: &mut Vm, object: Option<ObjectId>, name: &str, value: f64) -> Result<(), Error> {
    if let Some(o) = object {
        vm.set_member(o, name, Value::from(value))?;
    }
    Ok(())
}

fn object_arg(args: &[Value], i: usize) -> Option<ObjectId> {
    arg(args, i).as_object()
}

/// A new object of a built-in class, with these numeric properties.
fn new_with(vm: &mut Vm, class: &str, fields: &[(&str, f64)]) -> ObjectId {
    let proto = vm.prototype(class);
    let object = vm.alloc(proto, Kind::Ordinary);
    for (name, value) in fields {
        vm.define_member(object, name, Value::from(*value), 0);
    }
    object
}

fn point(vm: &mut Vm, x: f64, y: f64) -> Value {
    Value::Object(new_with(vm, "Point", &[("x", x), ("y", y)]))
}

fn rectangle(vm: &mut Vm, x: f64, y: f64, width: f64, height: f64) -> Value {
    Value::Object(new_with(
        vm,
        "Rectangle",
        &[("x", x), ("y", y), ("width", width), ("height", height)],
    ))
}

fn matrix(vm: &mut Vm, [a, b, c, d, tx, ty]: [f64; 6]) -> Value {
    Value::Object(new_with(
        vm,
        "Matrix",
        &[
            ("a", a),
            ("b", b),
            ("c", c),
            ("d", d),
            ("tx", tx),
            ("ty", ty),
        ],
    ))
}

/// Concatenate matrix `m` with (Ba, Bb, Bc, Bd, Btx, Bty): m becomes m * B, so B is applied after m.
fn concat_matrix(vm: &mut Vm, m: Option<ObjectId>, b: [f64; 6]) -> Result<(), Error> {
    let [ba, bb, bc, bd, btx, bty] = b;
    let a = num(vm, m, "a")?;
    let bb0 = num(vm, m, "b")?;
    let c = num(vm, m, "c")?;
    let d = num(vm, m, "d")?;
    let tx = num(vm, m, "tx")?;
    let ty = num(vm, m, "ty")?;
    put(vm, m, "a", a * ba + bb0 * bc)?;
    put(vm, m, "b", a * bb + bb0 * bd)?;
    put(vm, m, "c", c * ba + d * bc)?;
    put(vm, m, "d", c * bb + d * bd)?;
    put(vm, m, "tx", tx * ba + ty * bc + btx)?;
    put(vm, m, "ty", tx * bb + ty * bd + bty)
}

/// Days since 1970-01-01 to (year, month 0-11, day 1-31), proleptic Gregorian.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m - 1, d)
}

/// The fields of a date, from its time value (milliseconds since the epoch). None if invalid.
struct DateFields {
    year: i64,
    month: i64,
    date: i64,
    day: i64,
    hours: i64,
    minutes: i64,
    seconds: i64,
    milliseconds: i64,
}

fn date_fields(time: f64) -> Option<DateFields> {
    if !time.is_finite() || time.abs() > 8.64e15 {
        return None;
    }
    let ms = time as i64;
    let secs = ms.div_euclid(1000);
    let milliseconds = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let (year, month, date) = civil_from_days(days);
    Some(DateFields {
        year,
        month,
        date,
        day: (days + 4).rem_euclid(7),
        hours: secs_of_day / 3600,
        minutes: (secs_of_day / 60) % 60,
        seconds: secs_of_day % 60,
        milliseconds,
    })
}

#[derive(Clone, Copy)]
enum DateField {
    Year,
    Month,
    Date,
    Day,
    Hours,
    Minutes,
    Seconds,
    Milliseconds,
}

fn date_get(vm: &mut Vm, this: &Value, field: DateField) -> Result<Value, Error> {
    let time = num(vm, this.as_object(), "_time")?;
    let Some(f) = date_fields(time) else {
        return Ok(Value::from(f64::NAN));
    };
    let value = match field {
        DateField::Year => f.year,
        DateField::Month => f.month,
        DateField::Date => f.date,
        DateField::Day => f.day,
        DateField::Hours => f.hours,
        DateField::Minutes => f.minutes,
        DateField::Seconds => f.seconds,
        DateField::Milliseconds => f.milliseconds,
    };
    Ok(Value::from(value as f64))
}

fn date_method(
    vm: &mut Vm,
    this: Value,
    _args: &[Value],
    tag: &'static str,
) -> Result<Value, Error> {
    match tag {
        "getTime" => Ok(Value::from(num(vm, this.as_object(), "_time")?)),
        "getFullYear" => date_get(vm, &this, DateField::Year),
        "getMonth" => date_get(vm, &this, DateField::Month),
        "getDate" => date_get(vm, &this, DateField::Date),
        "getDay" => date_get(vm, &this, DateField::Day),
        "getHours" => date_get(vm, &this, DateField::Hours),
        "getMinutes" => date_get(vm, &this, DateField::Minutes),
        "getSeconds" => date_get(vm, &this, DateField::Seconds),
        "getMilliseconds" => date_get(vm, &this, DateField::Milliseconds),
        _ => Ok(Value::Undefined),
    }
}

fn point_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let x = number_arg(vm, args, 0, 0.0)?;
    let y = number_arg(vm, args, 1, 0.0)?;
    Ok(point(vm, x, y))
}

fn rectangle_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let x = number_arg(vm, args, 0, 0.0)?;
    let y = number_arg(vm, args, 1, 0.0)?;
    let w = number_arg(vm, args, 2, 0.0)?;
    let h = number_arg(vm, args, 3, 0.0)?;
    Ok(rectangle(vm, x, y, w, h))
}

/// The getter of a Rectangle edge: the tag is the edge's name.
fn rectangle_edge(
    vm: &mut Vm,
    this: Value,
    _args: &[Value],
    tag: &'static str,
) -> Result<Value, Error> {
    let o = this.as_object();
    let (x, y) = (num(vm, o, "x")?, num(vm, o, "y")?);
    let (w, h) = (num(vm, o, "width")?, num(vm, o, "height")?);
    Ok(Value::Number(match tag {
        "left" => x,
        "right" => x + w,
        "top" => y,
        _ => y + h,
    }))
}

fn matrix_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let a = number_arg(vm, args, 0, 1.0)?;
    let b = number_arg(vm, args, 1, 0.0)?;
    let c = number_arg(vm, args, 2, 0.0)?;
    let d = number_arg(vm, args, 3, 1.0)?;
    let tx = number_arg(vm, args, 4, 0.0)?;
    let ty = number_arg(vm, args, 5, 0.0)?;
    Ok(matrix(vm, [a, b, c, d, tx, ty]))
}

const COLOR_PROPS: [&str; 8] = [
    "redMultiplier",
    "greenMultiplier",
    "blueMultiplier",
    "alphaMultiplier",
    "redOffset",
    "greenOffset",
    "blueOffset",
    "alphaOffset",
];

fn color_transform_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let proto = vm.prototype("ColorTransform");
    let object = vm.alloc(proto, Kind::Ordinary);
    for (i, name) in COLOR_PROPS.iter().enumerate() {
        let default = if i < 4 { 1.0 } else { 0.0 };
        let value = number_arg(vm, args, i, default)?;
        vm.define_member(object, name, Value::from(value), 0);
    }
    Ok(Value::Object(object))
}

fn text_format_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    const PROPS: [&str; 13] = [
        "font",
        "size",
        "color",
        "bold",
        "italic",
        "underline",
        "url",
        "target",
        "align",
        "leftMargin",
        "rightMargin",
        "indent",
        "leading",
    ];
    let proto = vm.prototype("TextFormat");
    let object = vm.alloc(proto, Kind::Ordinary);
    for (i, name) in PROPS.iter().enumerate() {
        vm.define_member(object, name, arg(args, i), 0);
    }
    Ok(Value::Object(object))
}

fn date_construct(
    vm: &mut Vm,
    _this: Value,
    args: &[Value],
    _tag: &'static str,
) -> Result<Value, Error> {
    let time = match arg(args, 0) {
        Value::Number(n) => n,
        _ => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as f64)
            .unwrap_or(0.0),
    };
    let proto = vm.prototype("Date");
    let object = vm.alloc(proto, Kind::Ordinary);
    vm.define_member(object, "_time", Value::from(time), DONT_ENUM);
    Ok(Value::Object(object))
}

impl Vm {
    pub(crate) fn install_misc(&mut self) {
        // flash.geom lives on the flash object. Create it if nothing else did.
        let global = self.global;
        let flash = match self
            .get_member(global, "flash")
            .unwrap_or_default()
            .as_object()
        {
            Some(flash) => flash,
            None => {
                let flash = self.new_object();
                self.define_member(global, "flash", Value::Object(flash), DONT_ENUM);
                flash
            }
        };
        let geom = match self
            .get_member(flash, "geom")
            .unwrap_or_default()
            .as_object()
        {
            Some(geom) => geom,
            None => {
                let geom = self.new_object();
                self.define_member(flash, "geom", Value::Object(geom), DONT_ENUM);
                geom
            }
        };

        // Each class is also put on flash.geom (the global definition stays, too)
        let define_geom = |vm: &mut Vm, name: &str| {
            let value = vm.get_member(global, name).unwrap_or_default();
            vm.define_member(geom, name, value, DONT_ENUM);
        };

        // flash.geom.Point(x, y)
        let point_proto = self.new_named("Object");
        let point_ctor = self.native(point_construct, Some(point_construct), "Point");
        self.make_class("Point", point_ctor, point_proto);
        define_geom(self, "Point");
        self.install_point_methods(point_proto, point_ctor);

        // flash.geom.Rectangle(x, y, width, height)
        let rect_proto = self.new_named("Object");
        let rect_ctor = self.native(rectangle_construct, Some(rectangle_construct), "Rectangle");
        self.make_class("Rectangle", rect_ctor, rect_proto);
        define_geom(self, "Rectangle");
        self.install_rectangle_methods(rect_proto);

        // flash.geom.Matrix(a, b, c, d, tx, ty)
        let matrix_proto = self.new_named("Object");
        let matrix_ctor = self.native(matrix_construct, Some(matrix_construct), "Matrix");
        self.make_class("Matrix", matrix_ctor, matrix_proto);
        define_geom(self, "Matrix");
        self.install_matrix_methods(matrix_proto);

        // flash.geom.ColorTransform
        let color_proto = self.new_named("Object");
        let color_ctor = self.native(
            color_transform_construct,
            Some(color_transform_construct),
            "ColorTransform",
        );
        self.make_class("ColorTransform", color_ctor, color_proto);
        define_geom(self, "ColorTransform");
        self.method(color_proto, "concat", |vm, this, args, _| {
            // this is applied first, then the argument
            let o = this.as_object();
            let second = object_arg(args, 0);
            for i in 0..4 {
                let m1 = num(vm, o, COLOR_PROPS[i])?;
                let m2 = num(vm, second, COLOR_PROPS[i])?;
                let o1 = num(vm, o, COLOR_PROPS[i + 4])?;
                let o2 = num(vm, second, COLOR_PROPS[i + 4])?;
                put(vm, o, COLOR_PROPS[i], m1 * m2)?;
                put(vm, o, COLOR_PROPS[i + 4], o1 * m2 + o2)?;
            }
            Ok(Value::Undefined)
        });
        self.method(color_proto, "toString", |vm, this, _, _| {
            let o = this.as_object();
            let mut s = String::from("(");
            for (i, name) in COLOR_PROPS.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                let v = num(vm, o, name)?;
                s.push_str(&format!("{}={}", name, crate::avm::number_to_string(v, 10)));
            }
            s.push(')');
            Ok(Value::from(s))
        });

        // Date([milliseconds]) and its getters
        let date_proto = self.new_named("Object");
        let date_ctor = self.native(date_construct, Some(date_construct), "Date");
        self.make_class("Date", date_ctor, date_proto);
        for name in [
            "getTime",
            "getFullYear",
            "getMonth",
            "getDate",
            "getDay",
            "getHours",
            "getMinutes",
            "getSeconds",
            "getMilliseconds",
        ] {
            self.method_tagged(date_proto, name, name, date_method);
        }

        // TextFormat(font, size, color, bold, italic, underline, url, target, align, ...)
        let text_format_proto = self.new_named("Object");
        let text_format_ctor = self.native(
            text_format_construct,
            Some(text_format_construct),
            "TextFormat",
        );
        self.make_class("TextFormat", text_format_ctor, text_format_proto);
    }

    fn install_point_methods(&mut self, proto: ObjectId, ctor: ObjectId) {
        self.method(proto, "add", |vm, this, args, _| {
            let (o, p) = (this.as_object(), object_arg(args, 0));
            let x = num(vm, o, "x")? + num(vm, p, "x")?;
            let y = num(vm, o, "y")? + num(vm, p, "y")?;
            Ok(point(vm, x, y))
        });
        self.method(proto, "subtract", |vm, this, args, _| {
            let (o, p) = (this.as_object(), object_arg(args, 0));
            let x = num(vm, o, "x")? - num(vm, p, "x")?;
            let y = num(vm, o, "y")? - num(vm, p, "y")?;
            Ok(point(vm, x, y))
        });
        self.method(proto, "clone", |vm, this, _, _| {
            let o = this.as_object();
            let x = num(vm, o, "x")?;
            let y = num(vm, o, "y")?;
            Ok(point(vm, x, y))
        });
        self.method(proto, "equals", |vm, this, args, _| {
            let Some(p) = object_arg(args, 0) else {
                return Ok(Value::Boolean(false));
            };
            let o = this.as_object();
            let equal = num(vm, o, "x")? == num(vm, Some(p), "x")?
                && num(vm, o, "y")? == num(vm, Some(p), "y")?;
            Ok(Value::Boolean(equal))
        });
        self.method(proto, "offset", |vm, this, args, _| {
            let o = this.as_object();
            let dx = number_arg(vm, args, 0, 0.0)?;
            let dy = number_arg(vm, args, 1, 0.0)?;
            let x = num(vm, o, "x")? + dx;
            let y = num(vm, o, "y")? + dy;
            put(vm, o, "x", x)?;
            put(vm, o, "y", y)?;
            Ok(Value::Undefined)
        });
        self.method(proto, "normalize", |vm, this, args, _| {
            let o = this.as_object();
            let x = num(vm, o, "x")?;
            let y = num(vm, o, "y")?;
            let length = (x * x + y * y).sqrt();
            if length > 0.0 {
                let scale = number_arg(vm, args, 0, 1.0)? / length;
                put(vm, o, "x", x * scale)?;
                put(vm, o, "y", y * scale)?;
            }
            Ok(Value::Undefined)
        });
        self.method(proto, "toString", |vm, this, _, _| {
            let o = this.as_object();
            let x = num(vm, o, "x")?;
            let y = num(vm, o, "y")?;
            Ok(Value::from(format!(
                "(x={}, y={})",
                crate::avm::number_to_string(x, 10),
                crate::avm::number_to_string(y, 10)
            )))
        });

        // Point.distance(a, b), Point.interpolate(a, b, f), Point.polar(length, angle)
        self.method_tagged(ctor, "distance", "distance", |vm, _, args, _| {
            let (a, b) = (object_arg(args, 0), object_arg(args, 1));
            let dx = num(vm, a, "x")? - num(vm, b, "x")?;
            let dy = num(vm, a, "y")? - num(vm, b, "y")?;
            Ok(Value::from((dx * dx + dy * dy).sqrt()))
        });
        self.method_tagged(ctor, "interpolate", "interpolate", |vm, _, args, _| {
            let (a, b) = (object_arg(args, 0), object_arg(args, 1));
            let f = number_arg(vm, args, 2, 0.0)?;
            // f = 1 gives the first point, f = 0 the second one
            let x = num(vm, a, "x")? * f + num(vm, b, "x")? * (1.0 - f);
            let y = num(vm, a, "y")? * f + num(vm, b, "y")? * (1.0 - f);
            Ok(point(vm, x, y))
        });
        self.method_tagged(ctor, "polar", "polar", |vm, _, args, _| {
            let length = number_arg(vm, args, 0, 0.0)?;
            let angle = number_arg(vm, args, 1, 0.0)?;
            Ok(point(vm, length * angle.cos(), length * angle.sin()))
        });
    }

    fn install_rectangle_methods(&mut self, proto: ObjectId) {
        // The edges are read-only accessors in Flash 8 (`left` is x, `right` x + width, `top` y, `bottom` y + height).
        // The GUI movies place their pickers by them (`GetGlobalBounds().left` and `.bottom`: the tactics condition
        // picker, `SizeAndPositionSecondaryPicker`); without them the menus opened at the screen's corner.
        // ponytail: getters only; a write to an edge (which moves the size in Flash) is dropped.
        for edge in ["left", "right", "top", "bottom"] {
            let getter = self.native(rectangle_edge, None, edge);
            self.add_property(proto, edge, Some(getter), None);
        }
        self.method(proto, "clone", |vm, this, _, _| {
            let o = this.as_object();
            let (x, y) = (num(vm, o, "x")?, num(vm, o, "y")?);
            let (w, h) = (num(vm, o, "width")?, num(vm, o, "height")?);
            Ok(rectangle(vm, x, y, w, h))
        });
        self.method(proto, "contains", |vm, this, args, _| {
            let o = this.as_object();
            let px = number_arg(vm, args, 0, 0.0)?;
            let py = number_arg(vm, args, 1, 0.0)?;
            Ok(Value::Boolean(inside(vm, o, px, py)?))
        });
        self.method(proto, "containsPoint", |vm, this, args, _| {
            let o = this.as_object();
            let p = object_arg(args, 0);
            let (px, py) = (num(vm, p, "x")?, num(vm, p, "y")?);
            Ok(Value::Boolean(inside(vm, o, px, py)?))
        });
        self.method(proto, "containsRectangle", |vm, this, args, _| {
            let (o, r) = (this.as_object(), object_arg(args, 0));
            let (rx, ry) = (num(vm, r, "x")?, num(vm, r, "y")?);
            let (rw, rh) = (num(vm, r, "width")?, num(vm, r, "height")?);
            let (ox, oy) = (num(vm, o, "x")?, num(vm, o, "y")?);
            let (ow, oh) = (num(vm, o, "width")?, num(vm, o, "height")?);
            Ok(Value::Boolean(
                rx >= ox && ry >= oy && rx + rw <= ox + ow && ry + rh <= oy + oh,
            ))
        });
        self.method(proto, "intersects", |vm, this, args, _| {
            let (x1, y1, x2, y2) = intersection(vm, this.as_object(), object_arg(args, 0))?;
            Ok(Value::Boolean(x2 > x1 && y2 > y1))
        });
        self.method(proto, "intersection", |vm, this, args, _| {
            let (x1, y1, x2, y2) = intersection(vm, this.as_object(), object_arg(args, 0))?;
            if x2 > x1 && y2 > y1 {
                return Ok(rectangle(vm, x1, y1, x2 - x1, y2 - y1));
            }
            Ok(rectangle(vm, 0.0, 0.0, 0.0, 0.0))
        });
        self.method(proto, "union", |vm, this, args, _| {
            let (o, r) = (this.as_object(), object_arg(args, 0));
            let (ox, oy) = (num(vm, o, "x")?, num(vm, o, "y")?);
            let (ow, oh) = (num(vm, o, "width")?, num(vm, o, "height")?);
            let (rx, ry) = (num(vm, r, "x")?, num(vm, r, "y")?);
            let (rw, rh) = (num(vm, r, "width")?, num(vm, r, "height")?);
            let x1 = ox.min(rx);
            let y1 = oy.min(ry);
            let x2 = (ox + ow).max(rx + rw);
            let y2 = (oy + oh).max(ry + rh);
            Ok(rectangle(vm, x1, y1, x2 - x1, y2 - y1))
        });
        self.method(proto, "isEmpty", |vm, this, _, _| {
            let o = this.as_object();
            Ok(Value::Boolean(
                num(vm, o, "width")? <= 0.0 || num(vm, o, "height")? <= 0.0,
            ))
        });
        self.method(proto, "offset", |vm, this, args, _| {
            let o = this.as_object();
            let dx = number_arg(vm, args, 0, 0.0)?;
            let dy = number_arg(vm, args, 1, 0.0)?;
            let x = num(vm, o, "x")? + dx;
            let y = num(vm, o, "y")? + dy;
            put(vm, o, "x", x)?;
            put(vm, o, "y", y)?;
            Ok(Value::Undefined)
        });
        self.method(proto, "inflate", |vm, this, args, _| {
            let o = this.as_object();
            let dx = number_arg(vm, args, 0, 0.0)?;
            let dy = number_arg(vm, args, 1, 0.0)?;
            let x = num(vm, o, "x")? - dx;
            let y = num(vm, o, "y")? - dy;
            let w = num(vm, o, "width")? + 2.0 * dx;
            let h = num(vm, o, "height")? + 2.0 * dy;
            put(vm, o, "x", x)?;
            put(vm, o, "y", y)?;
            put(vm, o, "width", w)?;
            put(vm, o, "height", h)?;
            Ok(Value::Undefined)
        });
        self.method(proto, "equals", |vm, this, args, _| {
            let Some(r) = object_arg(args, 0) else {
                return Ok(Value::Boolean(false));
            };
            let o = this.as_object();
            let same = num(vm, o, "x")? == num(vm, Some(r), "x")?
                && num(vm, o, "y")? == num(vm, Some(r), "y")?
                && num(vm, o, "width")? == num(vm, Some(r), "width")?
                && num(vm, o, "height")? == num(vm, Some(r), "height")?;
            Ok(Value::Boolean(same))
        });
        self.method(proto, "toString", |vm, this, _, _| {
            let o = this.as_object();
            let x = num(vm, o, "x")?;
            let y = num(vm, o, "y")?;
            let w = num(vm, o, "width")?;
            let h = num(vm, o, "height")?;
            Ok(Value::from(format!(
                "(x={}, y={}, w={}, h={})",
                crate::avm::number_to_string(x, 10),
                crate::avm::number_to_string(y, 10),
                crate::avm::number_to_string(w, 10),
                crate::avm::number_to_string(h, 10)
            )))
        });
    }

    fn install_matrix_methods(&mut self, proto: ObjectId) {
        self.method(proto, "identity", |vm, this, _, _| {
            let o = this.as_object();
            for (name, value) in [
                ("a", 1.0),
                ("b", 0.0),
                ("c", 0.0),
                ("d", 1.0),
                ("tx", 0.0),
                ("ty", 0.0),
            ] {
                put(vm, o, name, value)?;
            }
            Ok(Value::Undefined)
        });
        self.method(proto, "clone", |vm, this, _, _| {
            let o = this.as_object();
            let mut values = [0.0; 6];
            for (i, name) in ["a", "b", "c", "d", "tx", "ty"].iter().enumerate() {
                values[i] = num(vm, o, name)?;
            }
            Ok(matrix(vm, values))
        });
        self.method(proto, "concat", |vm, this, args, _| {
            let m = object_arg(args, 0);
            let mut b = [0.0; 6];
            for (i, name) in ["a", "b", "c", "d", "tx", "ty"].iter().enumerate() {
                b[i] = num(vm, m, name)?;
            }
            concat_matrix(vm, this.as_object(), b)?;
            Ok(Value::Undefined)
        });
        self.method(proto, "translate", |vm, this, args, _| {
            let tx = number_arg(vm, args, 0, 0.0)?;
            let ty = number_arg(vm, args, 1, 0.0)?;
            concat_matrix(vm, this.as_object(), [1.0, 0.0, 0.0, 1.0, tx, ty])?;
            Ok(Value::Undefined)
        });
        self.method(proto, "scale", |vm, this, args, _| {
            let sx = number_arg(vm, args, 0, 1.0)?;
            let sy = number_arg(vm, args, 1, 1.0)?;
            concat_matrix(vm, this.as_object(), [sx, 0.0, 0.0, sy, 0.0, 0.0])?;
            Ok(Value::Undefined)
        });
        self.method(proto, "rotate", |vm, this, args, _| {
            let angle = number_arg(vm, args, 0, 0.0)?;
            let (cs, sn) = (angle.cos(), angle.sin());
            concat_matrix(vm, this.as_object(), [cs, sn, -sn, cs, 0.0, 0.0])?;
            Ok(Value::Undefined)
        });
        self.method(proto, "transformPoint", |vm, this, args, _| {
            let o = this.as_object();
            let p = object_arg(args, 0);
            let x = num(vm, p, "x")?;
            let y = num(vm, p, "y")?;
            let (a, b, c, d) = (
                num(vm, o, "a")?,
                num(vm, o, "b")?,
                num(vm, o, "c")?,
                num(vm, o, "d")?,
            );
            let (tx, ty) = (num(vm, o, "tx")?, num(vm, o, "ty")?);
            Ok(point(vm, a * x + c * y + tx, b * x + d * y + ty))
        });
        self.method(proto, "invert", |vm, this, _, _| {
            let o = this.as_object();
            let (a, b) = (num(vm, o, "a")?, num(vm, o, "b")?);
            let (c, d) = (num(vm, o, "c")?, num(vm, o, "d")?);
            let (tx, ty) = (num(vm, o, "tx")?, num(vm, o, "ty")?);
            let det = a * d - b * c;
            if det == 0.0 {
                return Ok(Value::Undefined);
            }
            put(vm, o, "a", d / det)?;
            put(vm, o, "b", -b / det)?;
            put(vm, o, "c", -c / det)?;
            put(vm, o, "d", a / det)?;
            put(vm, o, "tx", (c * ty - d * tx) / det)?;
            put(vm, o, "ty", (b * tx - a * ty) / det)?;
            Ok(Value::Undefined)
        });
        self.method(proto, "toString", |vm, this, _, _| {
            let o = this.as_object();
            let mut parts = Vec::new();
            for name in ["a", "b", "c", "d", "tx", "ty"] {
                let v = num(vm, o, name)?;
                parts.push(format!("{}={}", name, crate::avm::number_to_string(v, 10)));
            }
            Ok(Value::from(format!("({})", parts.join(", "))))
        });
    }
}

/// Is the point inside a rectangle (left and top edges included, right and bottom excluded)?
fn inside(vm: &mut Vm, rect: Option<ObjectId>, px: f64, py: f64) -> Result<bool, Error> {
    let x = num(vm, rect, "x")?;
    let y = num(vm, rect, "y")?;
    let w = num(vm, rect, "width")?;
    let h = num(vm, rect, "height")?;
    Ok(px >= x && px < x + w && py >= y && py < y + h)
}

/// The overlap of two rectangles, as (x1, y1, x2, y2).
fn intersection(
    vm: &mut Vm,
    a: Option<ObjectId>,
    b: Option<ObjectId>,
) -> Result<(f64, f64, f64, f64), Error> {
    let (ax, ay) = (num(vm, a, "x")?, num(vm, a, "y")?);
    let (aw, ah) = (num(vm, a, "width")?, num(vm, a, "height")?);
    let (bx, by) = (num(vm, b, "x")?, num(vm, b, "y")?);
    let (bw, bh) = (num(vm, b, "width")?, num(vm, b, "height")?);
    Ok((
        ax.max(bx),
        ay.max(by),
        (ax + aw).min(bx + bw),
        (ay + ah).min(by + bh),
    ))
}
