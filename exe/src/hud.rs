use rocketsim_vis::debug::{Color, DebugRenderer, DebugResult, GroupHandle, TextAlign};

use crate::playback::Playback;

const GROUP_NAME: &str = "rlbotsim/match-hud";
const BACKGROUND: Color = Color::BLACK.with_alpha(0.75);

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HudState {
    pub blue: u32,
    pub orange: u32,
    pub seconds: u32,
    pub overtime: bool,
    pub countdown: Option<u32>,
    pub playback: Playback,
}

pub struct MatchHud {
    group: GroupHandle,
    last: Option<HudState>,
}

impl MatchHud {
    pub fn new(renderer: DebugRenderer) -> Self {
        Self {
            group: renderer.group(GROUP_NAME),
            last: None,
        }
    }

    pub fn update(&mut self, state: HudState) -> DebugResult<()> {
        if self.last == Some(state) {
            return Ok(());
        }

        let HudState {
            blue,
            orange,
            seconds,
            overtime,
            countdown,
            playback,
        } = state;
        let minutes = seconds / 60;
        let seconds = seconds % 60;
        let prefix = if overtime { "OT " } else { "" };
        self.group.draw(|draw| {
            draw.text_2d([0.36, 0.07], format!("Blue {blue}"))
                .align(TextAlign::Right)
                .size(24.0)
                .color(Color::BLUE)
                .background(Some(BACKGROUND));
            draw.text_2d([0.5, 0.07], format!("{prefix}{minutes}:{seconds:02}"))
                .align(TextAlign::Center)
                .size(24.0)
                .background(Some(BACKGROUND));
            draw.text_2d([0.64, 0.07], format!("{orange} Orange"))
                .size(24.0)
                .color(Color::ORANGE)
                .background(Some(BACKGROUND));
            draw.text_2d([0.5, 0.14], playback.label())
                .align(TextAlign::Center)
                .background(Some(BACKGROUND));
            if let Some(countdown) = countdown {
                draw.text_2d([0.5, 0.38], countdown.to_string())
                    .align(TextAlign::Center)
                    .size(64.0)
                    .background(Some(BACKGROUND));
            }
        })?;
        self.last = Some(state);
        Ok(())
    }
}
