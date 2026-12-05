mod app;
mod funnel;
mod palette;
mod theme;
mod tour;
mod view;

use anyhow::{Context as _, Result};
use gpui::{
    App, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, actions, point, prelude::*, px,
    size,
};
use revu_core::{Repo, Review, Settings};

actions!(revu, [Quit]);

fn usage() -> ! {
    let themes: Vec<_> = theme::Preset::ALL.iter().map(|p| p.id()).collect();
    eprintln!("usage: revu-app [REPO_DIR] [--base REF] [--head REF] [--pr URL_OR_NUMBER] [--tour] [--split] [--theme {}]", themes.join("|"));
    eprintln!("settings are saved in {}", Settings::default_path().map_or("(no home directory)".into(), |p| p.display().to_string()));
    std::process::exit(2)
}

fn main() -> Result<()> {
    let (mut dir, mut base, mut head) = (".".to_string(), None, None);
    let mut pr = None;
    let mut tour = false;
    let mut layout = None;
    let mut theme_override = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--pr" => pr = Some(args.next().unwrap_or_else(|| usage())),
            "--tour" => tour = true,
            "--base" => base = Some(args.next().unwrap_or_else(|| usage())),
            "--head" => head = Some(args.next().unwrap_or_else(|| usage())),
            "--split" => layout = Some(app::Layout::Split),
            "--theme" => theme_override = Some(args.next().and_then(|id| theme::Preset::from_id(&id)).unwrap_or_else(|| usage())),
            "-h" | "--help" => usage(),
            _ => dir = a,
        }
    }

    // Load before opening a window so errors land in the terminal, not a blank window.
    let repo = Repo::discover(&dir)?;
    let review = Review::load_source(repo, base.as_deref(), head.as_deref(), pr.as_deref(), 3)?;
    let store = review.store().context("couldn't open the comment store")?;
    // A bad or missing settings file never stops the app: it starts on defaults and says why.
    let settings_path = Settings::default_path();
    let (settings, settings_warning) = settings_path.as_deref().map_or((Settings::default(), None), Settings::load);
    let launch = app::Launch { settings, settings_path, settings_warning, layout, theme: theme_override, tour };

    Application::new().run(move |cx: &mut App| {
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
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
