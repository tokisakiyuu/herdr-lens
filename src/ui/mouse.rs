use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    widgets::{List, ListState},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Click,
    Drag,
    Release,
    Scroll(isize),
}

impl Action {
    pub fn from_event(event: MouseEvent) -> Option<(Self, Position)> {
        let action = match event.kind {
            MouseEventKind::Down(MouseButton::Left) => Self::Click,
            MouseEventKind::Drag(MouseButton::Left) => Self::Drag,
            MouseEventKind::Up(MouseButton::Left) => Self::Release,
            MouseEventKind::ScrollUp => Self::Scroll(-3),
            MouseEventKind::ScrollDown => Self::Scroll(3),
            _ => return None,
        };
        Some((action, Position::new(event.column, event.row)))
    }
}

#[derive(Default)]
pub(super) struct ListHit {
    pub area: Rect,
    offset: usize,
    manual: bool,
}

impl ListHit {
    pub fn row(&self, position: Position) -> Option<usize> {
        self.area
            .contains(position)
            .then(|| self.offset + usize::from(position.y - self.area.y))
    }

    pub fn follow(&mut self) {
        self.manual = false;
    }

    pub fn scroll(&mut self, delta: isize, count: usize) {
        self.offset = self
            .offset
            .saturating_add_signed(delta)
            .min(count.saturating_sub(usize::from(self.area.height).max(1)));
        self.manual = true;
    }

    pub fn offset(&mut self, area: Rect, count: usize, state: &ListState) -> usize {
        self.area = area;
        if self.manual {
            self.offset = self
                .offset
                .min(count.saturating_sub(usize::from(area.height).max(1)));
        } else if let Some(selected) = state.selected() {
            self.offset = state
                .offset()
                .min(selected)
                .max((selected + 1).saturating_sub(usize::from(area.height).max(1)));
        } else {
            self.offset = state.offset();
        }
        self.offset
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        list: List<'_>,
        area: Rect,
        count: usize,
        state: &mut ListState,
    ) {
        let offset = self.offset(area, count, state);
        if self.manual {
            let visible = offset..offset + usize::from(area.height);
            let mut viewport = ListState::default()
                .with_offset(offset)
                .with_selected(state.selected().filter(|row| visible.contains(row)));
            frame.render_stateful_widget(list, area, &mut viewport);
        } else {
            frame.render_stateful_widget(list, area, state);
            self.offset = state.offset();
        }
    }
}
