//! A text field and text area. Keeps its own layout so only edits and resizes shape text again.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, GlobalElementId, Hsla, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point,
    ScrollEvent, SharedString, Style, TextAlign, TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine, actions, fill, point,
    prelude::*, px, relative, size,
};
use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation;

use crate::i18n::Label;
use crate::theme::{MONO, Theme, UI, theme};

actions!(
    editor,
    [
        Backspace, Delete, DeleteWord, Left, Right, Up, Down, WordLeft, WordRight, Home, End, Top, Bottom, SelectLeft, SelectRight, SelectUp,
        SelectDown, SelectWordLeft, SelectWordRight, SelectHome, SelectEnd, SelectAll, Copy, Cut, Paste, Undo, Redo, Enter
    ]
);

/// Each undo step is a whole copy of the text, so long texts get fewer of them.
const MOST_UNDO_BYTES: usize = 16_000_000;

/// Keeps at most 200 steps, and always the last one.
fn forget_oldest(undo: &mut Vec<Snapshot>) {
    let mut bytes = 0;
    let fit = undo.iter().rev().take(200).take_while(|(text, _)| {
        bytes += text.len();
        bytes <= MOST_UNDO_BYTES
    });
    let keep = fit.count().max(1);
    undo.drain(..undo.len().saturating_sub(keep));
}

pub fn bind_keys(cx: &mut App) {
    const EDITOR: Option<&str> = Some("Editor");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, EDITOR),
        KeyBinding::new("shift-backspace", Backspace, EDITOR),
        KeyBinding::new("ctrl-backspace", DeleteWord, EDITOR),
        KeyBinding::new("delete", Delete, EDITOR),
        KeyBinding::new("left", Left, EDITOR),
        KeyBinding::new("right", Right, EDITOR),
        KeyBinding::new("up", Up, EDITOR),
        KeyBinding::new("down", Down, EDITOR),
        KeyBinding::new("ctrl-left", WordLeft, EDITOR),
        KeyBinding::new("ctrl-right", WordRight, EDITOR),
        KeyBinding::new("home", Home, EDITOR),
        KeyBinding::new("end", End, EDITOR),
        KeyBinding::new("ctrl-home", Top, EDITOR),
        KeyBinding::new("ctrl-end", Bottom, EDITOR),
        KeyBinding::new("shift-left", SelectLeft, EDITOR),
        KeyBinding::new("shift-right", SelectRight, EDITOR),
        KeyBinding::new("shift-up", SelectUp, EDITOR),
        KeyBinding::new("shift-down", SelectDown, EDITOR),
        KeyBinding::new("ctrl-shift-left", SelectWordLeft, EDITOR),
        KeyBinding::new("ctrl-shift-right", SelectWordRight, EDITOR),
        KeyBinding::new("shift-home", SelectHome, EDITOR),
        KeyBinding::new("shift-end", SelectEnd, EDITOR),
        KeyBinding::new("ctrl-a", SelectAll, EDITOR),
        KeyBinding::new("ctrl-c", Copy, EDITOR),
        KeyBinding::new("ctrl-x", Cut, EDITOR),
        KeyBinding::new("ctrl-v", Paste, EDITOR),
        KeyBinding::new("ctrl-z", Undo, EDITOR),
        KeyBinding::new("ctrl-shift-z", Redo, EDITOR),
        KeyBinding::new("ctrl-y", Redo, EDITOR),
        KeyBinding::new("enter", Enter, EDITOR),
    ]);
}

pub enum EditorEvent {
    Changed,
    /// Enter in a single-line field.
    Submitted,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Line,
    /// A single line that sits against the right edge, for option rows.
    LineRight,
    Area,
    /// A text area that can be selected and copied but not edited.
    Output,
}

struct Layout {
    lines: SmallVec<[WrappedLine; 1]>,
    /// Byte offset and top of each line.
    starts: Vec<(usize, Pixels)>,
    height: Pixels,
    width: Pixels,
    wrap: Pixels,
    dark: bool,
}

type Snapshot = (SharedString, Range<usize>);

pub struct Editor {
    focus: FocusHandle,
    mode: Mode,
    text: SharedString,
    placeholder: SharedString,
    mono: bool,
    json: bool,
    marks: Vec<Range<usize>>,
    selection: Range<usize>,
    reversed: bool,
    composing: Option<Range<usize>>,
    dragging: bool,
    scroll: Point<Pixels>,
    follow_cursor: bool,
    layout: Option<Rc<Layout>>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

impl EventEmitter<EditorEvent> for Editor {}

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Editor {
    pub fn new(mode: Mode, placeholder: impl Label, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            mode,
            text: SharedString::default(),
            placeholder: placeholder.label(),
            mono: false,
            json: false,
            marks: Vec::new(),
            selection: 0..0,
            reversed: false,
            composing: None,
            dragging: false,
            scroll: point(px(0.), px(0.)),
            follow_cursor: false,
            layout: None,
            bounds: Bounds::default(),
            line_height: px(20.),
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Replaces the text without reporting a change.
    pub fn set_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let text = self.sanitize(text);
        if text == self.text.as_ref() {
            return;
        }
        self.text = text.into();
        self.selection = if self.mode == Mode::Output { 0..0 } else { self.text.len()..self.text.len() };
        self.scroll = point(px(0.), px(0.));
        self.composing = None;
        self.undo.clear();
        self.redo.clear();
        self.layout = None;
        cx.notify();
    }

    pub fn set_json(&mut self, json: bool) {
        if self.json != json {
            self.json = json;
            self.layout = None;
        }
    }

    pub fn set_marks(&mut self, marks: Vec<Range<usize>>, cx: &mut Context<Self>) {
        if self.marks != marks {
            self.marks = marks;
            self.layout = None;
            cx.notify();
        }
    }

    fn multiline(&self) -> bool {
        matches!(self.mode, Mode::Area | Mode::Output)
    }

    fn sanitize(&self, text: &str) -> String {
        let text = text.replace("\r\n", "\n");
        if self.multiline() { text } else { text.replace(['\n', '\r'], " ") }
    }

    fn cursor(&self) -> usize {
        if self.reversed { self.selection.start } else { self.selection.end }
    }

    fn move_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        self.selection = offset..offset;
        self.reversed = false;
        self.follow_cursor = true;
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let anchor = if self.reversed { self.selection.end } else { self.selection.start };
        self.reversed = offset < anchor;
        self.selection = offset.min(anchor)..offset.max(anchor);
        self.follow_cursor = true;
        cx.notify();
    }

    fn previous(&self, offset: usize) -> usize {
        self.text[..offset].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    fn next(&self, offset: usize) -> usize {
        self.text[offset..].graphemes(true).next().map_or(offset, |g| offset + g.len())
    }

    fn word_left(&self) -> usize {
        self.text[..self.cursor()].unicode_word_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn word_right(&self) -> usize {
        let at = self.cursor();
        self.text[at..].unicode_word_indices().next().map_or(self.text.len(), |(i, word)| at + i + word.len())
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor()].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        let at = self.cursor();
        self.text[at..].find('\n').map_or(self.text.len(), |i| at + i)
    }

    /// Where the cursor lands one row up or down.
    fn vertical(&self, down: bool) -> usize {
        if !self.multiline() {
            return if down { self.text.len() } else { 0 };
        }
        let Some(position) = self.position_of(self.cursor()) else { return self.cursor() };
        let y = position.y + self.line_height * if down { 1.5 } else { -0.5 };
        self.index_at(point(position.x, y))
    }

    /// Position of a byte offset, relative to the top left of the text.
    fn position_of(&self, offset: usize) -> Option<Point<Pixels>> {
        let layout = self.layout.as_ref()?;
        if self.text.is_empty() {
            return Some(point(self.indent(layout), px(0.)));
        }
        let ix = layout.starts.partition_point(|(start, _)| *start <= offset).checked_sub(1)?;
        let (start, top) = layout.starts[ix];
        let position = layout.lines[ix].position_for_index(offset - start, self.line_height)?;
        Some(point(position.x + self.indent(layout), position.y + top))
    }

    /// The byte offset nearest to a position relative to the top left of the text.
    fn index_at(&self, position: Point<Pixels>) -> usize {
        let Some(layout) = &self.layout else { return 0 };
        if self.text.is_empty() || position.y < px(0.) {
            return 0;
        }
        if position.y >= layout.height {
            return self.text.len();
        }
        let Some(ix) = layout.starts.partition_point(|(_, top)| *top <= position.y).checked_sub(1) else { return 0 };
        let (start, top) = layout.starts[ix];
        let inside = point((position.x - self.indent(layout)).max(px(0.)), position.y - top);
        let (Ok(found) | Err(found)) = layout.lines[ix].closest_index_for_position(inside, self.line_height);
        start + found
    }

    fn indent(&self, layout: &Layout) -> Pixels {
        if self.mode == Mode::LineRight { (self.bounds.size.width - layout.width - px(2.)).max(px(0.)) } else { px(0.) }
    }

    fn index_at_mouse(&self, position: Point<Pixels>) -> usize {
        let local = position - self.bounds.origin - self.scroll;
        self.index_at(if self.multiline() { local } else { point(local.x, px(1.)) })
    }

    fn edit(&mut self, range: Range<usize>, new: &str, cx: &mut Context<Self>) {
        if self.mode == Mode::Output {
            return;
        }
        let new = self.sanitize(new);
        // Typing groups into one undo step until a space, a jump or a deletion.
        let typing = range.is_empty() && new.chars().count() == 1 && new != " " && new != "\n";
        let continues = typing && self.composing.is_none() && self.undo.last().is_some_and(|(_, sel)| sel.end < range.start) && self.redo.is_empty();
        if !continues || self.text[..range.start].ends_with([' ', '\n']) {
            self.undo.push((self.text.clone(), self.selection.clone()));
            forget_oldest(&mut self.undo);
        }
        self.redo.clear();
        self.text = format!("{}{new}{}", &self.text[..range.start], &self.text[range.end..]).into();
        self.marks.clear();
        self.layout = None;
        self.move_to(range.start + new.len(), cx);
        cx.emit(EditorEvent::Changed);
    }

    fn restore(&mut self, back: bool, cx: &mut Context<Self>) {
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some((text, selection)) = from.pop() else { return };
        to.push((self.text.clone(), self.selection.clone()));
        self.text = text;
        self.selection = selection;
        self.reversed = false;
        self.marks.clear();
        self.layout = None;
        self.follow_cursor = true;
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    fn delete_to(&mut self, offset: usize, cx: &mut Context<Self>) {
        let range = if self.selection.is_empty() {
            offset.min(self.cursor())..offset.max(self.cursor())
        } else {
            self.selection.clone()
        };
        if !range.is_empty() {
            self.edit(range, "", cx);
        }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if !self.selection.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.text[self.selection.clone()].to_string()));
        }
    }

    fn enter(&mut self, _: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Area => self.edit(self.selection.clone(), "\n", cx),
            Mode::Output => {}
            _ => cx.emit(EditorEvent::Submitted),
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        cx.stop_propagation();
        let index = self.index_at_mouse(event.position);
        self.dragging = event.click_count == 1;
        match event.click_count {
            2 => {
                let word = self.text.split_word_bound_indices().find(|(i, word)| (*i..*i + word.len()).contains(&index)).map(|(i, word)| i..i + word.len());
                if let Some(word) = word {
                    self.move_to(word.start, cx);
                    self.select_to(word.end, cx);
                }
            }
            3 => {
                self.move_to(index, cx);
                let (start, end) = (self.line_start(), self.line_end());
                self.move_to(start, cx);
                self.select_to(end, cx);
            }
            _ if event.modifiers.shift => self.select_to(index, cx),
            _ => self.move_to(index, cx),
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.dragging && event.pressed_button == Some(MouseButton::Left) {
            self.select_to(self.index_at_mouse(event.position), cx);
        }
    }

    fn wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if !self.multiline() {
            return;
        }
        let before = self.scroll.y;
        self.scroll.y += event.delta.pixel_delta(self.line_height * 2.).y;
        self.clamp_scroll();
        if self.scroll.y != before {
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn clamp_scroll(&mut self) {
        let Some(layout) = &self.layout else { return };
        self.scroll.y = self.scroll.y.min(px(0.)).max((self.bounds.size.height - layout.height).min(px(0.)));
        self.scroll.x = self.scroll.x.min(px(0.)).max((self.bounds.size.width - layout.width - px(2.)).min(px(0.)));
    }

    fn runs(&self, base: TextRun, t: &Theme) -> Vec<TextRun> {
        // Every point where the look changes, then one run between each pair.
        let mut colors: Vec<(Range<usize>, Hsla)> = if self.json { json_colors(&self.text, t) } else { Vec::new() };
        colors.sort_by_key(|(range, _)| range.start);
        let mut cuts: Vec<usize> = vec![0, self.text.len()];
        cuts.extend(colors.iter().map(|(range, _)| range).chain(&self.marks).chain(&self.composing).flat_map(|range| [range.start, range.end]));
        cuts.sort_unstable();
        cuts.dedup();
        let mark = Hsla { a: 0.35, ..t.orange };
        let (mut color_ix, mut mark_ix) = (0, 0);
        cuts.windows(2)
            .map(|cut| {
                let at = cut[0];
                while colors.get(color_ix).is_some_and(|(range, _)| range.end <= at) {
                    color_ix += 1;
                }
                while self.marks.get(mark_ix).is_some_and(|range| range.end <= at) {
                    mark_ix += 1;
                }
                TextRun {
                    len: cut[1] - at,
                    color: colors.get(color_ix).filter(|(range, _)| range.contains(&at)).map_or(base.color, |(_, color)| *color),
                    background_color: self.marks.get(mark_ix).filter(|range| range.contains(&at)).map(|_| mark),
                    underline: self
                        .composing
                        .as_ref()
                        .filter(|range| range.contains(&at))
                        .map(|_| UnderlineStyle { color: Some(base.color), thickness: px(1.), wavy: false }),
                    ..base.clone()
                }
            })
            .collect()
    }

    fn lay_out(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &App) {
        let t = theme(cx);
        self.bounds = bounds;
        self.line_height = window.line_height();
        let wrap = bounds.size.width;
        let fresh = self.layout.as_ref().is_some_and(|layout| layout.dark == t.dark && (!self.multiline() || layout.wrap == wrap));
        if !fresh {
            let style = window.text_style();
            let empty = self.text.is_empty();
            let shown = if empty { self.placeholder.clone() } else { self.text.clone() };
            let base = TextRun {
                len: shown.len(),
                font: style.font(),
                color: if empty { t.text_faint } else { style.color },
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let runs = if empty { vec![base] } else { self.runs(base, &t) };
            let font_size = style.font_size.to_pixels(window.rem_size());
            let lines = window
                .text_system()
                .shape_text(shown, font_size, &runs, self.multiline().then_some(wrap), None)
                .unwrap_or_default();
            let (mut offset, mut top, mut width) = (0, px(0.), px(0.));
            let starts = lines
                .iter()
                .map(|line| {
                    let start = (offset, top);
                    let area = line.size(self.line_height);
                    offset += line.len() + 1;
                    top += area.height;
                    width = width.max(area.width);
                    start
                })
                .collect();
            self.layout = Some(Rc::new(Layout { lines, starts, height: top, width, wrap, dark: t.dark }));
        }
        if std::mem::take(&mut self.follow_cursor)
            && let Some(cursor) = self.position_of(self.cursor())
        {
            let view = bounds.size;
            if cursor.y + self.scroll.y < px(0.) {
                self.scroll.y = -cursor.y;
            } else if cursor.y + self.line_height + self.scroll.y > view.height {
                self.scroll.y = view.height - cursor.y - self.line_height;
            }
            if cursor.x + self.scroll.x < px(0.) {
                self.scroll.x = -cursor.x;
            } else if cursor.x + px(2.) + self.scroll.x > view.width {
                self.scroll.x = view.width - cursor.x - px(2.);
            }
        }
        self.clamp_scroll();
    }

    fn to_utf16(&self, offset: usize) -> usize {
        self.text[..offset].encode_utf16().count()
    }

    fn index_from_utf16(&self, offset: usize) -> usize {
        let mut count = 0;
        for (i, c) in self.text.char_indices() {
            if count >= offset {
                return i;
            }
            count += c.len_utf16();
        }
        self.text.len()
    }

    fn range_index_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.index_from_utf16(range.start)..self.index_from_utf16(range.end)
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.to_utf16(range.start)..self.to_utf16(range.end)
    }
}

/// Colors for the parts of a JSON text. Lenient, because it also runs on text with comments around it.
fn json_colors(text: &str, t: &Theme) -> Vec<(Range<usize>, Hsla)> {
    let bytes = text.as_bytes();
    let mut colors = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' && bytes[i] != b'\n' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                while !text.is_char_boundary(i) {
                    i += 1;
                }
                let is_key = text[i..].trim_start().starts_with(':');
                colors.push((start..i, if is_key { t.green } else { t.text }));
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = text[i..].find('\n').map_or(text.len(), |n| i + n);
                colors.push((start..i, t.text_faint));
            }
            b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => {
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || b"+-.".contains(&bytes[i])) {
                    i += 1;
                }
                colors.push((start..i, t.accent_text));
            }
            b'{' | b'}' | b'[' | b']' | b',' | b':' => {
                i += 1;
                colors.push((start..i, t.text_soft));
            }
            // Other words, like the ones after a date label, stay plain.
            c if c.is_ascii_alphabetic() => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    colors
}

impl EntityInputHandler for Editor {
    fn text_for_range(&mut self, range: Range<usize>, actual: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let range = self.range_index_from_utf16(&range);
        actual.replace(self.range_to_utf16(&range));
        Some(self.text[range].to_string())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: self.range_to_utf16(&self.selection), reversed: self.reversed })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composing.as_ref().map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.composing = None;
        self.layout = None;
        cx.notify();
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        let range = range.map(|r| self.range_index_from_utf16(&r)).or(self.composing.take()).unwrap_or(self.selection.clone());
        self.edit(range, text, cx);
    }

    fn replace_and_mark_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, selected: Option<Range<usize>>, _: &mut Window, cx: &mut Context<Self>) {
        if self.mode == Mode::Output {
            return;
        }
        let range = range.map(|r| self.range_index_from_utf16(&r)).or(self.composing.clone()).unwrap_or(self.selection.clone());
        let start = range.start;
        self.edit(range, text, cx);
        self.composing = (!text.is_empty()).then(|| start..start + text.len());
        if let Some(selected) = selected {
            let base = self.to_utf16(start);
            self.selection = self.range_index_from_utf16(&(base + selected.start..base + selected.end));
        }
    }

    fn bounds_for_range(&mut self, range: Range<usize>, bounds: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let at = self.position_of(self.index_from_utf16(range.start))?;
        Some(Bounds::new(bounds.origin + self.scroll + at, size(px(1.), self.line_height)))
    }

    fn character_index_for_point(&mut self, position: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.to_utf16(self.index_at_mouse(position)))
    }

    fn accepts_text_input(&self, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.mode != Mode::Output
    }
}

struct TextElement(Entity<Editor>);

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = if self.0.read(cx).multiline() { relative(1.).into() } else { window.line_height().into() };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        self.0.update(cx, |editor, cx| editor.lay_out(bounds, window, cx));
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&gpui::InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        let t = theme(cx);
        let focus = self.0.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);

        let editor = self.0.read(cx);
        let Some(layout) = editor.layout.clone() else { return };
        let (line_height, scroll) = (editor.line_height, editor.scroll);
        let origin = bounds.origin + scroll + point(editor.indent(&layout), px(0.));
        let focused = focus.is_focused(window);
        let mut quads = Vec::new();
        if !editor.selection.is_empty()
            && let (Some(from), Some(to)) = (editor.position_of(editor.selection.start), editor.position_of(editor.selection.end))
        {
            let base = bounds.origin + scroll;
            let color = Hsla { a: if focused { 0.38 } else { 0.18 }, ..t.accent };
            let mut row = from.y.max(-scroll.y - line_height);
            while row <= to.y && row + scroll.y < bounds.size.height {
                let left = if row <= from.y { from.x } else { px(0.) };
                let right = if row >= to.y { to.x } else { bounds.size.width };
                quads.push(fill(Bounds::from_corners(base + point(left, row), base + point(right.max(left), row + line_height)), color));
                row += line_height;
            }
        }
        let cursor = (focused && editor.selection.is_empty() && editor.mode != Mode::Output)
            .then(|| editor.position_of(editor.cursor()))
            .flatten()
            .map(|at| fill(Bounds::new(bounds.origin + scroll + at, size(px(1.5), line_height)), t.accent));

        window.with_content_mask(Some(gpui::ContentMask { bounds: bounds.dilate(px(1.)) }), |window| {
            for quad in quads {
                window.paint_quad(quad);
            }
            let first = layout.starts.partition_point(|(_, top)| *top + scroll.y < px(0.)).saturating_sub(1);
            for (line, (_, top)) in layout.lines.iter().zip(&layout.starts).skip(first) {
                if *top + scroll.y > bounds.size.height {
                    break;
                }
                let at = origin + point(px(0.), *top);
                let _ = line.paint_background(at, line_height, TextAlign::Left, None, window, cx);
                let _ = line.paint(at, line_height, TextAlign::Left, None, window, cx);
            }
            if let Some(cursor) = cursor {
                window.paint_quad(cursor);
            }
            if layout.height > bounds.size.height + px(1.) {
                let track = bounds.size.height;
                let thumb = (track * (track / layout.height)).max(px(28.));
                let y = (track - thumb) * (-scroll.y / (layout.height - track));
                let bar = Bounds::new(bounds.top_right() + point(px(-5.), y), size(px(5.), thumb));
                window.paint_quad(fill(bar, Hsla { a: 0.28, ..t.text_soft }).corner_radii(px(2.5)));
            }
        });
    }
}

impl Render for Editor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        gpui::div()
            .key_context("Editor")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .w_full()
            .when(self.multiline(), |d| d.h_full())
            .font_family(if self.mono { MONO } else { UI })
            .text_color(t.text)
            .line_height(px(if self.multiline() { 20. } else { 18. }))
            .on_action(cx.listener(|this, _: &Backspace, _, cx| this.delete_to(this.previous(this.cursor()), cx)))
            .on_action(cx.listener(|this, _: &Delete, _, cx| this.delete_to(this.next(this.cursor()), cx)))
            .on_action(cx.listener(|this, _: &DeleteWord, _, cx| this.delete_to(this.word_left(), cx)))
            .on_action(cx.listener(|this, _: &Left, _, cx| {
                let to = if this.selection.is_empty() { this.previous(this.cursor()) } else { this.selection.start };
                this.move_to(to, cx)
            }))
            .on_action(cx.listener(|this, _: &Right, _, cx| {
                let to = if this.selection.is_empty() { this.next(this.cursor()) } else { this.selection.end };
                this.move_to(to, cx)
            }))
            // Single-line fields leave the arrows to whatever holds them, like the search list.
            .when(self.multiline(), |d| {
                d.on_action(cx.listener(|this, _: &Up, _, cx| this.move_to(this.vertical(false), cx)))
                    .on_action(cx.listener(|this, _: &Down, _, cx| this.move_to(this.vertical(true), cx)))
            })
            .on_action(cx.listener(|this, _: &WordLeft, _, cx| this.move_to(this.word_left(), cx)))
            .on_action(cx.listener(|this, _: &WordRight, _, cx| this.move_to(this.word_right(), cx)))
            .on_action(cx.listener(|this, _: &Home, _, cx| this.move_to(this.line_start(), cx)))
            .on_action(cx.listener(|this, _: &End, _, cx| this.move_to(this.line_end(), cx)))
            .on_action(cx.listener(|this, _: &Top, _, cx| this.move_to(0, cx)))
            .on_action(cx.listener(|this, _: &Bottom, _, cx| this.move_to(this.text.len(), cx)))
            .on_action(cx.listener(|this, _: &SelectLeft, _, cx| this.select_to(this.previous(this.cursor()), cx)))
            .on_action(cx.listener(|this, _: &SelectRight, _, cx| this.select_to(this.next(this.cursor()), cx)))
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.select_to(this.vertical(false), cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.select_to(this.vertical(true), cx)))
            .on_action(cx.listener(|this, _: &SelectWordLeft, _, cx| this.select_to(this.word_left(), cx)))
            .on_action(cx.listener(|this, _: &SelectWordRight, _, cx| this.select_to(this.word_right(), cx)))
            .on_action(cx.listener(|this, _: &SelectHome, _, cx| this.select_to(this.line_start(), cx)))
            .on_action(cx.listener(|this, _: &SelectEnd, _, cx| this.select_to(this.line_end(), cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selection = 0..this.text.len();
                this.reversed = false;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Cut, _, cx| {
                this.copy(cx);
                if !this.selection.is_empty() {
                    this.edit(this.selection.clone(), "", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Paste, _, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    this.edit(this.selection.clone(), &text, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Undo, _, cx| this.restore(true, cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.restore(false, cx)))
            .on_action(cx.listener(Self::enter))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging = false))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.dragging = false))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::wheel))
            .child(TextElement(cx.entity()))
    }
}
