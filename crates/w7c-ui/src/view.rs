//! Which screen is in front. One [`View`] says it, and [`go`] is the only way to get another:
//! a screen can't be open underneath something that hides it.
//!
//! Questions that need a tap first (a ringing timer, a confirmation) are not views: they are
//! drawn over whichever view is in front ([`prompt`]).

use crate::Prompt;

/// What fills the screen under the top bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    /// The home screen: the open view (a scene) when it's in front, else a page.
    Home,
    Notes(NotesShowing),
    Lists,
}

/// What the notes screen shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotesShowing {
    /// One session's notes; `from_all`: opened from All notes, so closing them goes back there.
    Session { from_all: bool },
    /// The sessions on the card.
    All,
}

/// A full-screen screen over the base. Closing it shows the base again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    None,
    Settings,
    Setup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    base: Base,
    cover: Cover,
    /// The home screen's page shown, or last shown.
    page: usize,
    /// The open view (a scene) is in front of the home screen's pages.
    on_scene: bool,
}

/// What can change the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    /// The Home button: from the open view to the page behind it, from that page back to the
    /// view, and from any other screen to the first page.
    HomeButton,
    /// A scene was shown: the open view comes in front.
    Scene,
    Notes(NotesShowing),
    Lists,
    CloseNotes,
    CloseLists,
    Settings,
    CloseSettings,
    Setup,
    CloseSetup,
    /// A swipe across the home screen: the page after (1) or before (-1).
    Turn(i32),
    /// A page of the home screen (a live program's).
    Page(usize),
    /// Nothing asked for: the scene or the pages changed under the view.
    Settle,
}

/// What the user is looking at, for the device ([`crate::Backend::front_changed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Front {
    /// The open view: what the assistant showed, a saved view, or a live program's test round.
    Scene,
    /// The home screen's page `page`, as [`voice_core::live::pages`] counts them.
    Home { page: usize },
    Notes,
    Lists,
    Settings,
    Setup,
}

impl View {
    /// The first page of the home screen.
    pub const START: View = View { base: Base::Home, cover: Cover::None, page: 0, on_scene: false };

    pub fn base(self) -> Base {
        self.base
    }

    pub fn cover(self) -> Cover {
        self.cover
    }

    /// The home screen's page shown, or last shown.
    pub fn page(self) -> usize {
        self.page
    }

    /// The home screen shows the open view, not a page.
    pub fn on_scene(self) -> bool {
        self.on_scene
    }

    pub fn front(self) -> Front {
        match (self.cover, self.base) {
            (Cover::Settings, _) => Front::Settings,
            (Cover::Setup, _) => Front::Setup,
            (Cover::None, Base::Notes(_)) => Front::Notes,
            (Cover::None, Base::Lists) => Front::Lists,
            (Cover::None, Base::Home) if self.on_scene => Front::Scene,
            (Cover::None, Base::Home) => Front::Home { page: self.page },
        }
    }
}

/// The view after `go`. `has_scene`: a view (a scene) is open; `pages`: the home screen's
/// pages now (at least one). The result never names a scene or page that isn't there.
pub fn go(view: View, go: Go, has_scene: bool, pages: usize) -> View {
    let mut v = view;
    match go {
        Go::HomeButton => {
            if v.base == Base::Home {
                v.on_scene = !v.on_scene;
            } else {
                v.base = Base::Home;
                v.page = 0;
                v.on_scene = false;
            }
        }
        Go::Scene => {
            v.base = Base::Home;
            v.on_scene = true;
        }
        Go::Notes(showing) => v.base = Base::Notes(showing),
        Go::Lists => v.base = Base::Lists,
        Go::CloseNotes => match v.base {
            Base::Notes(NotesShowing::Session { from_all: true }) => v.base = Base::Notes(NotesShowing::All),
            Base::Notes(_) => v.base = Base::Home,
            Base::Home | Base::Lists => {}
        },
        Go::CloseLists => {
            if v.base == Base::Lists {
                v.base = Base::Home;
            }
        }
        Go::Settings => v.cover = Cover::Settings,
        Go::CloseSettings => {
            if v.cover == Cover::Settings {
                v.cover = Cover::None;
            }
        }
        Go::Setup => v.cover = Cover::Setup,
        Go::CloseSetup => {
            if v.cover == Cover::Setup {
                v.cover = Cover::None;
            }
        }
        Go::Turn(by) => {
            if v.base == Base::Home && v.cover == Cover::None && !v.on_scene {
                v.page = v.page.saturating_add_signed(by as isize);
            }
        }
        Go::Page(page) => {
            v.base = Base::Home;
            v.page = page;
            v.on_scene = false;
        }
        Go::Settle => {}
    }
    v.on_scene &= has_scene;
    v.page = v.page.min(pages.max(1) - 1);
    v
}

/// The question in front: one at a time, a ringing timer first, then what the assistant may
/// not do without a tap ([`crate::UiEvent::Ask`]), then whether to stop the recording.
pub fn prompt(ringing: bool, asked: bool, stop_asked: bool) -> Prompt {
    if ringing {
        Prompt::Ringing
    } else if asked {
        Prompt::Confirm
    } else if stop_asked {
        Prompt::StopCapture
    } else {
        Prompt::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: NotesShowing = NotesShowing::Session { from_all: false };

    /// Every `go` in turn, with a scene up and three pages.
    fn after(steps: &[Go]) -> View {
        steps.iter().fold(View::START, |v, step| go(v, *step, true, 3))
    }

    #[test]
    fn a_screen_opened_over_the_scene_is_in_front() {
        // The notes button with the assistant's scene up: the notes show, and the scene is kept.
        let v = after(&[Go::Scene, Go::Notes(SESSION)]);
        assert_eq!((v.front(), v.on_scene()), (Front::Notes, true));
        assert_eq!(after(&[Go::Scene, Go::Notes(SESSION), Go::CloseNotes]).front(), Front::Scene);
        let v = after(&[Go::Scene, Go::Lists]);
        assert_eq!((v.front(), v.on_scene()), (Front::Lists, true));
        assert_eq!(after(&[Go::Scene, Go::Lists, Go::CloseLists]).front(), Front::Scene);
        // One replaces the other.
        assert_eq!(after(&[Go::Notes(SESSION), Go::Lists]).front(), Front::Lists);
        assert_eq!(after(&[Go::Lists, Go::Notes(NotesShowing::All)]).front(), Front::Notes);
    }

    #[test]
    fn a_scene_comes_in_front_of_notes_and_lists_but_not_settings() {
        assert_eq!(after(&[Go::Notes(SESSION), Go::Scene]).front(), Front::Scene);
        assert_eq!(after(&[Go::Lists, Go::Scene]).front(), Front::Scene);
        assert_eq!(after(&[Go::Settings, Go::Scene]).front(), Front::Settings);
        assert_eq!(after(&[Go::Settings, Go::Scene, Go::CloseSettings]).front(), Front::Scene);
    }

    #[test]
    fn the_home_button_is_the_first_page_from_another_screen() {
        let home = Front::Home { page: 0 };
        for steps in [&[Go::Notes(SESSION)][..], &[Go::Lists], &[Go::Scene, Go::Lists], &[Go::Turn(1), Go::Notes(NotesShowing::All)]] {
            let mut steps = steps.to_vec();
            steps.push(Go::HomeButton);
            assert_eq!(after(&steps).front(), home, "{steps:?}");
        }
    }

    #[test]
    fn the_home_button_flips_between_the_view_and_the_page_behind_it() {
        // From the view to the page last shown, and back.
        let v = after(&[Go::Turn(2), Go::Scene, Go::HomeButton]);
        assert_eq!((v.front(), v.on_scene()), (Front::Home { page: 2 }, false));
        assert_eq!(after(&[Go::Turn(2), Go::Scene, Go::HomeButton, Go::HomeButton]).front(), Front::Scene);
        assert_eq!(after(&[Go::Turn(2), Go::Scene, Go::HomeButton, Go::HomeButton, Go::HomeButton]).front(), Front::Home { page: 2 });
        // Pages turn behind the view once it's behind, and the view comes back over the new one.
        let v = after(&[Go::Scene, Go::HomeButton, Go::Turn(1)]);
        assert_eq!(v.front(), Front::Home { page: 1 });
        assert_eq!(go(v, Go::HomeButton, true, 3).front(), Front::Scene);
        // From another screen: the first page, whatever was under it.
        assert_eq!(after(&[Go::Turn(1), Go::Lists, Go::HomeButton]).front(), Front::Home { page: 0 });
        assert_eq!(after(&[Go::Scene, Go::Notes(SESSION), Go::HomeButton]).front(), Front::Home { page: 0 });
        // Nothing to flip to.
        let home = go(View::START, Go::Turn(1), false, 3);
        assert_eq!(go(home, Go::HomeButton, false, 3), home);
        // Under settings nothing shows until settings closes.
        assert_eq!(after(&[Go::Scene, Go::Settings, Go::HomeButton]).front(), Front::Settings);
    }

    #[test]
    fn closing_goes_back() {
        // Notes opened from All notes close to All notes, which closes to the page left.
        let v = after(&[Go::Turn(1), Go::Notes(NotesShowing::All), Go::Notes(NotesShowing::Session { from_all: true }), Go::CloseNotes]);
        assert_eq!(v.base(), Base::Notes(NotesShowing::All));
        assert_eq!(go(v, Go::CloseNotes, false, 3).front(), Front::Home { page: 1 });
        // Closing what isn't open changes nothing.
        let lists = after(&[Go::Lists]);
        assert_eq!(go(lists, Go::CloseNotes, false, 3), lists);
        assert_eq!(go(lists, Go::CloseSettings, false, 3), lists);
        // Settings and Wi-Fi setup close to what was under them.
        assert_eq!(after(&[Go::Lists, Go::Settings, Go::CloseSettings]).front(), Front::Lists);
        assert_eq!(after(&[Go::Notes(SESSION), Go::Settings, Go::Setup, Go::CloseSetup]).front(), Front::Notes);
        // A setup that closes when settings is in front leaves settings.
        assert_eq!(after(&[Go::Settings, Go::CloseSetup]).front(), Front::Settings);
        // Something opened under settings shows when settings closes.
        assert_eq!(after(&[Go::Settings, Go::Notes(SESSION), Go::CloseSettings]).front(), Front::Notes);
    }

    #[test]
    fn pages_turn_within_the_home_screen() {
        assert_eq!(after(&[Go::Turn(1)]).front(), Front::Home { page: 1 });
        assert_eq!(after(&[Go::Turn(1), Go::Turn(1), Go::Turn(1)]).front(), Front::Home { page: 2 });
        assert_eq!(after(&[Go::Turn(-1)]).front(), Front::Home { page: 0 });
        assert_eq!(after(&[Go::Page(2)]).front(), Front::Home { page: 2 });
        assert_eq!(after(&[Go::Page(9)]).front(), Front::Home { page: 2 });
        // Not from another screen.
        assert_eq!(after(&[Go::Lists, Go::Turn(1)]).page(), 0);
        assert_eq!(after(&[Go::Settings, Go::Turn(1)]).page(), 0);
        // A live program's page from the lists screen.
        assert_eq!(after(&[Go::Scene, Go::Lists, Go::Page(1)]).front(), Front::Home { page: 1 });
    }

    #[test]
    fn what_is_gone_is_not_shown() {
        // The scene went: the page shown before it.
        let v = after(&[Go::Turn(2), Go::Scene]);
        assert_eq!(v.front(), Front::Scene);
        assert_eq!(go(v, Go::Settle, false, 3).front(), Front::Home { page: 2 });
        // It went while the notes were in front: nothing moves, and the notes close to a page.
        let v = go(after(&[Go::Scene, Go::Notes(SESSION)]), Go::Settle, false, 3);
        assert_eq!(v.front(), Front::Notes);
        assert_eq!(go(v, Go::CloseNotes, false, 3).front(), Front::Home { page: 0 });
        // A page went.
        assert_eq!(go(after(&[Go::Turn(2)]), Go::Settle, false, 1).front(), Front::Home { page: 0 });
        // No scene to show.
        assert_eq!(go(View::START, Go::Scene, false, 1).front(), Front::Home { page: 0 });
    }

    #[test]
    fn one_question_at_a_time() {
        assert_eq!(prompt(true, true, true), Prompt::Ringing);
        assert_eq!(prompt(false, true, true), Prompt::Confirm);
        assert_eq!(prompt(false, false, true), Prompt::StopCapture);
        assert_eq!(prompt(false, false, false), Prompt::None);
    }
}
