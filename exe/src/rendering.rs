//! Convert RLBot render groups to retained `rocketsim_vis` groups.
//!
//! [`RenderGroups`] maps each RLBot numeric group id to the retained group
//! name `rlbot/render/{id}`. A new [`flat::RenderGroup`] replaces the group
//! with the same id. An empty group clears the group. A
//! [`flat::RemoveRenderGroup`] also clears the group.
//!
//! These render messages are supported:
//!
//! - `Line3D` with world, car, and ball anchors.
//! - `PolyLine3D` with world points.
//! - `String2D` and `String3D` with a world anchor.
//! - `Rect2D`.
//!
//! These render messages are not supported:
//!
//! - `Rect3D`. The viewer has no screen rectangle that follows a world point.
//! - A relative anchor on `String3D`. The viewer projects text at a world
//!   point. It cannot move text with a car or ball.
//! - A non-zero `world` offset together with a relative anchor. The relative
//!   anchor replaces the world offset.
//! - Ball anchors with an index other than zero. The simulation has one ball.
//! - Vertical text alignment. The viewer centers text vertically.
//!
//! Lines and polylines draw over the world. Text and rectangles are overlays.
//! Text size is `20 * scale` points, clamped to `4..=128`. Long text is
//! truncated to 1024 bytes. A polyline is truncated to 4096 points. A group is
//! truncated to 4096 items.
//!
//! A group submission error returns to the caller. Invalid and unsupported
//! items are skipped and logged. A warning for one group is logged only when
//! it first occurs.

use std::collections::HashMap;

use rlbot_flat::flat;
use rocketsim_vis::debug::{
    Anchor, Color, DebugRenderer, DebugResult, DepthMode, DrawList, GroupOptions,
    MAX_ITEMS_PER_GROUP, MAX_POLYLINE_POINTS, MAX_TEXT_LEN, TextAlign, Width,
};

const GROUP_PREFIX: &str = "rlbot/render";
const LINE_WIDTH: Width = Width::Pixels(2.0);
const LINE_DEPTH: DepthMode = DepthMode::Always;
const FONT_POINTS_PER_SCALE: f32 = 20.0;
const MIN_FONT_POINTS: f32 = 4.0;
const MAX_FONT_POINTS: f32 = 128.0;

/// Converts RLBot render groups into retained viewer groups.
///
/// Keep one instance for each attached viewer. The renderer clone shares the
/// retained scene with the viewer transport.
pub struct RenderGroups {
    renderer: DebugRenderer,
    /// Warning bits that were logged for each group during the last update.
    warned: HashMap<i32, u8>,
}

impl RenderGroups {
    /// Create a converter for an attached viewer.
    #[must_use]
    pub fn new(renderer: DebugRenderer) -> Self {
        Self {
            renderer,
            warned: HashMap::new(),
        }
    }

    /// Replace or clear the retained group for `group.id`.
    ///
    /// An empty `render_messages` list clears the group. If no message can be
    /// converted, the group is also cleared. Conversion errors return the
    /// viewer submission error. The previous group stays when submission fails.
    pub fn handle_group(&mut self, group: &flat::RenderGroup) -> DebugResult<()> {
        let id = group.id;
        let name = group_name(id);

        if group.render_messages.is_empty() {
            self.warned.remove(&id);
            self.renderer.clear_group(&name)?;
            return Ok(());
        }

        let previous = self.warned.get(&id).copied().unwrap_or(0);
        let mut warnings = Warnings::new(id, previous);
        let mut list = DrawList::with_capacity(group.render_messages.len());
        for message in &group.render_messages {
            convert_message(message, &mut list, &mut warnings);
        }

        if list.items.len() > MAX_ITEMS_PER_GROUP {
            list.items.truncate(MAX_ITEMS_PER_GROUP);
            warnings.warn(
                Warning::TruncatedGroup,
                "too many items; dropped the remaining items",
            );
        }

        if warnings.current == 0 {
            self.warned.remove(&id);
        } else {
            self.warned.insert(id, warnings.current);
        }

        if list.is_empty() {
            self.renderer.clear_group(&name)?;
            return Ok(());
        }

        self.renderer
            .replace_group(&name, list, GroupOptions::new())?;
        Ok(())
    }

    /// Clear the retained group for `message.id`.
    pub fn handle_remove(&mut self, message: &flat::RemoveRenderGroup) -> DebugResult<()> {
        self.warned.remove(&message.id);
        self.renderer.clear_group(&group_name(message.id))?;
        Ok(())
    }
}

fn group_name(id: i32) -> String {
    format!("{GROUP_PREFIX}/{id}")
}

#[repr(u8)]
#[derive(Clone, Copy)]
enum Warning {
    UnsupportedRect3d,
    RelativeTextAnchor,
    InvalidItem,
    TruncatedText,
    TruncatedPolyline,
    TruncatedGroup,
}

impl Warning {
    const fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

struct Warnings {
    id: i32,
    previous: u8,
    current: u8,
}

impl Warnings {
    fn new(id: i32, previous: u8) -> Self {
        Self {
            id,
            previous,
            current: 0,
        }
    }

    fn warn(&mut self, warning: Warning, message: &str) {
        let bit = warning.bit();
        if self.current & bit == 0 && self.previous & bit == 0 {
            let id = self.id;
            eprintln!("Render group {id}: {message}");
        }
        self.current |= bit;
    }
}

fn convert_message(message: &flat::RenderMessage, list: &mut DrawList, warnings: &mut Warnings) {
    match &message.variety {
        flat::RenderType::Line3D(line) => convert_line(line, list, warnings),
        flat::RenderType::PolyLine3D(line) => convert_polyline(line, list, warnings),
        flat::RenderType::String2D(text) => convert_string_2d(text, list, warnings),
        flat::RenderType::String3D(text) => convert_string_3d(text, list, warnings),
        flat::RenderType::Rect2D(rect) => convert_rect_2d(rect, list, warnings),
        flat::RenderType::Rect3D(_) => warnings.warn(
            Warning::UnsupportedRect3d,
            "Rect3D is not supported; skipped",
        ),
    }
}

fn convert_line(line: &flat::Line3D, list: &mut DrawList, warnings: &mut Warnings) {
    let (Some((start, start_anchor)), Some((end, end_anchor))) =
        (line_endpoint(&line.start), line_endpoint(&line.end))
    else {
        warnings.warn(
            Warning::InvalidItem,
            "line has an invalid endpoint; skipped",
        );
        return;
    };

    let color = convert_color(line.color);
    if matches!((&start_anchor, &end_anchor), (Anchor::World, Anchor::World)) {
        list.line(start, end, color, LINE_WIDTH, LINE_DEPTH);
    } else {
        list.anchored_line(
            start,
            end,
            (start_anchor, end_anchor),
            color,
            LINE_WIDTH,
            LINE_DEPTH,
        );
    }
}

fn line_endpoint(anchor: &flat::RenderAnchor) -> Option<([f32; 3], Anchor)> {
    match &anchor.relative {
        None => {
            let point = convert_vector(&anchor.world);
            finite_point(&point).then_some((point, Anchor::World))
        }
        Some(flat::RelativeAnchor::CarAnchor(car)) => {
            let offset = convert_vector(&car.local);
            finite_point(&offset).then_some((
                [0.0; 3],
                Anchor::Car {
                    car_id: car.index,
                    offset,
                },
            ))
        }
        Some(flat::RelativeAnchor::BallAnchor(ball)) if ball.index == 0 => {
            let offset = convert_vector(&ball.local);
            finite_point(&offset).then_some(([0.0; 3], Anchor::Ball { offset }))
        }
        Some(flat::RelativeAnchor::BallAnchor(_)) => None,
    }
}

fn convert_polyline(line: &flat::PolyLine3D, list: &mut DrawList, warnings: &mut Warnings) {
    if line.points.len() < 2 {
        warnings.warn(
            Warning::InvalidItem,
            "polyline needs at least 2 points; skipped",
        );
        return;
    }

    let mut points: Vec<[f32; 3]> = line.points.iter().map(convert_vector).collect();
    if points.iter().any(|point| !finite_point(point)) {
        warnings.warn(
            Warning::InvalidItem,
            "polyline has a non-finite point; skipped",
        );
        return;
    }

    if points.len() > MAX_POLYLINE_POINTS {
        points.truncate(MAX_POLYLINE_POINTS);
        warnings.warn(
            Warning::TruncatedPolyline,
            "polyline is too long; dropped the remaining points",
        );
    }

    list.polyline(
        points,
        convert_color(line.color),
        LINE_WIDTH,
        LINE_DEPTH,
        false,
    );
}

fn convert_string_2d(text: &flat::String2D, list: &mut DrawList, warnings: &mut Warnings) {
    let Some(label) = label_text(&text.text, warnings) else {
        return;
    };
    let Some(size) = label_size(text.scale) else {
        warnings.warn(Warning::InvalidItem, "text scale is not positive; skipped");
        return;
    };
    if !finite(&[text.x, text.y]) {
        warnings.warn(
            Warning::InvalidItem,
            "text has a non-finite position; skipped",
        );
        return;
    }

    list.label_screen(
        label,
        [text.x, text.y],
        size,
        convert_h_align(text.h_align),
        convert_color(text.foreground),
        background_color(text.background),
    );
}

fn convert_string_3d(text: &flat::String3D, list: &mut DrawList, warnings: &mut Warnings) {
    if text.anchor.relative.is_some() {
        warnings.warn(
            Warning::RelativeTextAnchor,
            "3D text with a relative anchor is not supported; skipped",
        );
        return;
    }

    let Some(label) = label_text(&text.text, warnings) else {
        return;
    };
    let Some(size) = label_size(text.scale) else {
        warnings.warn(Warning::InvalidItem, "text scale is not positive; skipped");
        return;
    };
    let position = convert_vector(&text.anchor.world);
    if !finite_point(&position) {
        warnings.warn(
            Warning::InvalidItem,
            "text has a non-finite position; skipped",
        );
        return;
    }

    list.label_world(
        label,
        position,
        size,
        convert_h_align(text.h_align),
        convert_color(text.foreground),
        background_color(text.background),
    );
}

fn convert_rect_2d(rect: &flat::Rect2D, list: &mut DrawList, warnings: &mut Warnings) {
    if !finite(&[rect.x, rect.y, rect.width, rect.height]) {
        warnings.warn(
            Warning::InvalidItem,
            "rectangle has a non-finite value; skipped",
        );
        return;
    }

    let (min_x, max_x) = horizontal_span(rect.x, rect.width, rect.h_align);
    let (min_y, max_y) = vertical_span(rect.y, rect.height, rect.v_align);
    list.rect(
        [min_x, min_y],
        [max_x, max_y],
        convert_color(rect.color),
        None,
        None,
    );
}

fn label_text(text: &str, warnings: &mut Warnings) -> Option<String> {
    if text.is_empty() {
        warnings.warn(Warning::InvalidItem, "text is empty; skipped");
        return None;
    }

    if text.len() > MAX_TEXT_LEN {
        warnings.warn(Warning::TruncatedText, "text is too long; truncated");
        return Some(text[..text.floor_char_boundary(MAX_TEXT_LEN)].to_owned());
    }

    Some(text.to_owned())
}

fn label_size(scale: f32) -> Option<f32> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }

    Some((scale * FONT_POINTS_PER_SCALE).clamp(MIN_FONT_POINTS, MAX_FONT_POINTS))
}

fn convert_h_align(align: flat::TextHAlign) -> TextAlign {
    match align {
        flat::TextHAlign::Left => TextAlign::Left,
        flat::TextHAlign::Center => TextAlign::Center,
        flat::TextHAlign::Right => TextAlign::Right,
    }
}

fn horizontal_span(position: f32, size: f32, align: flat::TextHAlign) -> (f32, f32) {
    let (start, end) = match align {
        flat::TextHAlign::Left => (position, position + size),
        flat::TextHAlign::Center => (position - size / 2.0, position + size / 2.0),
        flat::TextHAlign::Right => (position - size, position),
    };
    (start.min(end), start.max(end))
}

fn vertical_span(position: f32, size: f32, align: flat::TextVAlign) -> (f32, f32) {
    let (start, end) = match align {
        flat::TextVAlign::Top => (position, position + size),
        flat::TextVAlign::Center => (position - size / 2.0, position + size / 2.0),
        flat::TextVAlign::Bottom => (position - size, position),
    };
    (start.min(end), start.max(end))
}

fn convert_color(color: flat::Color) -> Color {
    Color::new(
        f32::from(color.r) / 255.0,
        f32::from(color.g) / 255.0,
        f32::from(color.b) / 255.0,
        f32::from(color.a) / 255.0,
    )
}

fn background_color(color: flat::Color) -> Option<Color> {
    (color.a != 0).then(|| convert_color(color))
}

fn convert_vector(vector: &flat::Vector3) -> [f32; 3] {
    [vector.x, vector.y, vector.z]
}

fn finite(values: &[f32]) -> bool {
    values.iter().all(|value| value.is_finite())
}

fn finite_point(point: &[f32; 3]) -> bool {
    finite(point)
}
