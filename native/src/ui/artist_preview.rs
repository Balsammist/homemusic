use super::*;

pub(super) struct ArtistCard {
    pub widget: gtk::Overlay,
    pub button: gtk::Button,
    pub name: gtk::Button,
    picture: gtk::Picture,
    name_label: gtk::Label,
    description: gtk::Label,
    statistics: gtk::Label,
    request: RefCell<String>,
}

impl ArtistCard {
    pub(super) fn new() -> Self {
        let button = gtk::Button::new();
        button.add_css_class("now-artist-about");
        button.set_halign(gtk::Align::Start);
        button.set_widget_name("now-artist-about");
        set_action_label(&button, "Об исполнителе");
        let body = gtk::Overlay::new();
        body.set_overflow(gtk::Overflow::Hidden);
        body.add_css_class("now-artist-card");
        body.set_widget_name("now-artist-card");
        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_shrink(true);
        picture.set_size_request(176, 176);
        picture.set_can_target(false);
        body.set_child(Some(&picture));
        let copy = vbox(5);
        copy.add_css_class("now-artist-card-text");
        copy.set_valign(gtk::Align::Fill);
        let title = hbox(8);
        title.append(&symbol("avatar-default-symbolic"));
        title.append(&label("Об исполнителе", ""));
        button.set_child(Some(&title));
        copy.append(&button);
        let spacer = vbox(0);
        spacer.set_vexpand(true);
        copy.append(&spacer);
        let name = gtk::Button::new();
        name.add_css_class("now-artist-name");
        name.set_widget_name("now-artist-name");
        name.set_halign(gtk::Align::Start);
        let name_label = label("", "track-title");
        name_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name.set_child(Some(&name_label));
        copy.append(&name);
        let statistics = label("", "");
        statistics.set_visible(false);
        statistics.set_ellipsize(gtk::pango::EllipsizeMode::End);
        copy.append(&statistics);
        let description = label("", "");
        description.set_wrap(true);
        description.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        description.set_lines(2);
        description.set_ellipsize(gtk::pango::EllipsizeMode::End);
        description.set_visible(false);
        copy.append(&description);
        body.add_overlay(&copy);
        body.set_visible(false);
        Self {
            widget: body,
            button,
            picture,
            name,
            name_label,
            description,
            statistics,
            request: RefCell::default(),
        }
    }

    pub(super) fn reset(&self, track: &Track) {
        self.widget.set_visible(!track.artist.trim().is_empty());
        if *self.request.borrow() != track.artist {
            self.name_label.set_text(&track.artist);
            set_action_label(&self.name, &track.artist);
            self.description.set_visible(false);
            self.statistics.set_visible(false);
            self.picture.set_paintable(None::<&gdk::Texture>);
        }
    }

    pub(super) fn populate(&self, ui: &Rc<Ui>, track: &Track) {
        if !self.widget.is_mapped()
            || track.artist.trim().is_empty()
            || *self.request.borrow() == track.artist
        {
            return;
        }
        let api = ui.api.clone();
        let data = track.clone();
        let (sender, receiver) = async_channel::bounded(1);
        if !ui.enrichment.run(move || {
            // A catalog portrait is preferred over an image from the article.
            let reference = data
                .artist_ref
                .clone()
                .or_else(|| data.nd_artist_id.as_ref().map(|id| format!("nd:{id}")));
            let portrait = catalog_portrait(&api, &data, reference.as_deref());
            let preview = details::artist_preview(&data, portrait.is_none());
            let image = portrait.or_else(|| preview.as_ref()?.image.clone());
            let _ = sender.send_blocking((image, preview));
        }) {
            return;
        }
        self.request.replace(track.artist.clone());
        let artist = track.artist.clone();
        let ui = Rc::downgrade(ui);
        glib::spawn_future_local(async move {
            let Ok((image, preview)) = receiver.recv().await else {
                return;
            };
            let Some(ui) = ui.upgrade() else { return };
            let card = &ui.now_artist_card;
            if *card.request.borrow() != artist
                || !ui
                    .current
                    .borrow()
                    .as_ref()
                    .is_some_and(|track| track.artist == artist)
            {
                return;
            }
            if let Some(image) = image {
                ui.load_cover(&image, &card.picture);
            }
            if let Some(preview) = preview {
                let summary = without_repeated_artist(&preview.summary, &artist);
                card.description.set_text(summary);
                card.description.set_visible(!summary.is_empty());
                if let Some(listeners) = preview.listeners {
                    card.statistics.set_text(&artist::count_label(
                        listeners as usize,
                        [
                            "слушатель Last.fm",
                            "слушателя Last.fm",
                            "слушателей Last.fm",
                        ],
                    ));
                    card.statistics.set_visible(true);
                }
            }
        });
    }
}

fn without_repeated_artist<'a>(summary: &'a str, artist: &str) -> &'a str {
    let count = artist.trim().chars().count();
    let boundary = summary.char_indices().nth(count).map_or(summary.len(), |(i, _)| i);
    let (lead, rest) = summary.split_at(boundary);
    if count > 0 && details::same(lead, artist)
        && rest.starts_with(|ch: char| ch.is_whitespace() || matches!(ch, '-' | '–' | '—' | ':' | ',' | '.'))
    {
        rest.trim_start_matches(|ch: char| ch.is_whitespace() || matches!(ch, '-' | '–' | '—' | ':' | ',' | '.'))
    } else {
        summary
    }
}

fn catalog_portrait(api: &Api, track: &Track, reference: Option<&str>) -> Option<String> {
    let candidate = reference
        .filter(|reference| !reference.starts_with("nd:"))
        .and_then(|reference| {
            let value = api
                .get_with_timeout(
                    &format!("/api/catalog/artist/{reference}"),
                    Duration::from_secs(4),
                )
                .ok()?;
            let artist = &value["artist"];
            details::same(artist["name"].as_str()?, &track.artist)
                .then(|| artist["picture_url"].as_str().map(str::to_owned))
                .flatten()
        });
    candidate.or_else(|| {
        let value = api
            .query_with_timeout(
                "/api/search",
                &[("q", &track.artist)],
                Duration::from_secs(4),
            )
            .ok()?;
        let artist = value["artists"].as_array()?.iter().find(|artist| {
            artist["name"]
                .as_str()
                .is_some_and(|name| details::same(name, &track.artist))
        })?;
        ["picture_url", "picture_small_url"]
            .into_iter()
            .find_map(|field| {
                artist[field]
                    .as_str()
                    .filter(|url| !url.is_empty())
                    .map(str::to_owned)
            })
    })
}
