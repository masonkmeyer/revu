mod app;
mod edit;
mod focus;
mod fonts;
mod funnel;
mod icon;
mod notes;
mod palette;
mod theme;
mod tour;
mod view;

use anyhow::{Context as _, Result};
use gpui::{
    App, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions, actions, point, prelude::*, px, size,
};
use revu_core::{Repo, Review, Settings};

actions!(revu, [Quit, ComparePending, CompareLastCommit, CompareMain, CompareParent]);

/// Options shared by the `revu` launcher and the development viewer binary.
#[derive(Default)]
pub struct Options {
    pub dir: std::path::PathBuf,
    pub base: Option<String>,
    pub head: Option<String>,
    pub tour: bool,
    pub split: bool,
    pub theme: Option<String>,
}

pub fn run(options: Options) -> Result<()> {
    let Options { dir, base, head, tour, split, theme } = options;
    let layout = split.then_some(app::Layout::Split);
    let theme_override = theme.map(|id| theme::Preset::from_id(&id)
        .with_context(|| format!("unknown theme `{id}`"))).transpose()?;
    // Load before opening a window so errors land in the terminal, not a blank window.
    let repo = Repo::discover(&dir)?;
    let review = Review::load_source(repo, base.as_deref(), head.as_deref(), 3)?;
    let store = review.store().context("couldn't open the comment store")?;
    // A bad or missing settings file never stops the app: it starts on defaults and says why.
    let settings_path = Settings::default_path();
    let (settings, settings_warning) = settings_path.as_deref().map_or((Settings::default(), None), Settings::load);
    let launch = app::Launch { settings, settings_path, settings_warning, layout, theme: theme_override, tour, watch: true };

    let has_parent = review.repo.parent_base().ok().flatten().is_some();
    Application::new().run(move |cx: &mut App| {
        icon::install();
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        let mut items = vec![
            MenuItem::action("Pending changes", ComparePending),
            MenuItem::action("Last commit", CompareLastCommit),
            MenuItem::action("Compare with main", CompareMain),
        ];
        if has_parent {
            items.push(MenuItem::action("Compare with parent", CompareParent));
        }
        cx.set_menus(vec![Menu { name: "Compare".into(), items }]);
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1380.), px(880.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("revu".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(16.), px(14.))),
                }),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| app::ReviewApp::new(review, store, launch, window, cx)),
        )
        .unwrap();
        cx.activate(true);
    });
    Ok(())
}
