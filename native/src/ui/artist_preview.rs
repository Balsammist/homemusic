use super::*;

pub(super) struct ArtistCard {
    pub widget: gtk::Overlay,
    pub button: gtk::Button,
    pub open: gtk::Button,
    picture: gtk::Picture,
    name_label: gtk::Label,
    description: gtk::Label,
    statistics: gtk::Label,
    identity: RefCell<Option<(String, Option<String>)>>,
    generation: Cell<u64>,
    requested: Cell<bool>,
}

impl ArtistCard {
    pub(super) fn new() -> Self {
        // The name and the card are siblings so activating either one cannot
        // also trigger the other action through event propagation.
        let body = gtk::Overlay::new();
        body.set_overflow(gtk::Overflow::Hidden);
        body.add_css_class("now-artist-card");
        body.set_widget_name("now-artist-card");
        body.set_vexpand(true);
        let button = gtk::Button::new();
        button.add_css_class("now-artist-about");
        button.set_widget_name("now-artist-about");
        button.set_focus_on_click(false);
        button.set_cursor_from_name(Some("pointer"));
        button.set_tooltip_text(Some("Об исполнителе"));
        body.set_child(Some(&button));

        let picture = gtk::Picture::new();
        picture.set_widget_name("now-artist-picture");
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_shrink(true);
        picture.set_can_target(false);
        let artwork = gtk::Overlay::new();
        artwork.set_overflow(gtk::Overflow::Hidden);
        button.set_child(Some(&artwork));
        // Portrait dimensions must not affect the layout as the image arrives.
        artwork.add_overlay(&picture);
        let copy = vbox(3);
        copy.add_css_class("now-artist-card-text");
        copy.set_can_target(false);
        let spacer = vbox(0);
        spacer.set_height_request(38);
        spacer.set_vexpand(true);
        copy.append(&spacer);
        let open = gtk::Button::new();
        open.add_css_class("now-artist-open");
        open.set_widget_name("now-artist-open");
        open.set_focus_on_click(false);
        open.set_cursor_from_name(Some("pointer"));
        open.set_halign(gtk::Align::Start);
        open.set_valign(gtk::Align::Start);
        open.set_margin_start(10);
        open.set_margin_end(10);
        open.set_margin_top(8);
        let name_label = label("", "now-artist-name");
        name_label.set_widget_name("now-artist-name");
        name_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name_label.set_single_line_mode(true);
        open.set_child(Some(&name_label));
        let statistics = label("", "");
        statistics.set_visible(false);
        statistics.set_ellipsize(gtk::pango::EllipsizeMode::End);
        copy.append(&statistics);
        let description = label("", "");
        description.set_widget_name("now-artist-description");
        description.set_wrap(true);
        description.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        description.set_lines(2);
        description.set_ellipsize(gtk::pango::EllipsizeMode::End);
        description.set_visible(false);
        copy.append(&description);
        let base = vbox(0);
        base.set_height_request(124);
        artwork.set_child(Some(&base));
        artwork.add_overlay(&copy);
        artwork.set_measure_overlay(&copy, true);
        body.add_overlay(&open);
        body.set_visible(false);
        Self {
            widget: body,
            button,
            picture,
            open,
            name_label,
            description,
            statistics,
            identity: RefCell::default(),
            generation: Cell::default(),
            requested: Cell::default(),
        }
    }

    pub(super) fn reset(&self, track: &Track) {
        let reference = track.artist_ref.as_ref().filter(|id| !id.is_empty()).cloned()
            .or_else(|| track.nd_artist_id.as_ref().filter(|id| !id.is_empty()).map(|id| format!("nd:{id}")));
        let identity = (track.artist.clone(), reference);
        if self.identity.borrow().as_ref() != Some(&identity) {
            self.identity.replace(Some(identity));
            self.generation.set(self.generation.get() + 1);
            self.requested.set(false);
            self.name_label.set_text(&track.artist);
            self.button.update_property(&[gtk::accessible::Property::Label(
                &format!("Об исполнителе · {}", track.artist),
            )]);
            self.open.update_property(&[gtk::accessible::Property::Label(
                &format!("Страница исполнителя · {}", track.artist),
            )]);
            self.description.set_visible(false);
            self.statistics.set_visible(false);
            self.picture.set_paintable(None::<&gdk::Texture>);
        }
        self.widget.set_visible(!track.artist.trim().is_empty());
    }

    pub(super) fn populate(&self, ui: &Rc<Ui>, track: &Track) {
        if !self.widget.is_mapped() || track.artist.trim().is_empty() || self.requested.replace(true) {
            return;
        }
        let generation = self.generation.get();
        let reference = self.identity.borrow().as_ref().and_then(|(_, reference)| reference.clone());
        let api = ui.api.clone();
        let data = track.clone();
        let weak = Rc::downgrade(ui);
        let (sender, receiver) = async_channel::bounded(2);
        if !ui.enrichment.run(move || {
            if let Some(preview) = details::saved_artist_preview(&api, &data) {
                let image = preview.image.as_deref().and_then(|url| decode_artwork(&api, url, 384).ok());
                if sender.send_blocking((image, Some(preview))).is_err() { return; }
            }
            let portrait = catalog_portrait(&api, &data, reference.as_deref());
            let needs_image = portrait.is_none();
            if let Some(portrait) = portrait
                && sender.send_blocking((Some(portrait), None)).is_err()
            {
                return;
            }
            let preview = details::artist_preview(&api, &data, needs_image);
            let image = if needs_image {
                preview.as_ref().and_then(|preview| preview.image.as_deref())
                    .and_then(|url| decode_artwork(&api, url, 384).ok())
            } else {
                None
            };
            let _ = sender.send_blocking((image, preview));
        }) {
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                let Some(ui) = weak.upgrade() else { return };
                let card = &ui.now_artist_card;
                if card.generation.get() == generation {
                    card.requested.set(false);
                    if let Some(track) = ui.current.borrow().as_ref() {
                        card.populate(&ui, track);
                    }
                }
            });
            return;
        }
        let artist = track.artist.clone();
        glib::spawn_future_local(async move {
            while let Ok((image, preview)) = receiver.recv().await {
                let Some(ui) = weak.upgrade() else { return };
                let card = &ui.now_artist_card;
                if card.generation.get() != generation {
                    return;
                }
                if let Some(image) = image {
                    card.picture.set_paintable(Some(&image));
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
            }
            if let Some(ui) = weak.upgrade() {
                let card = &ui.now_artist_card;
                if card.generation.get() == generation && card.picture.paintable().is_none() {
                    card.requested.set(false);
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

fn catalog_portrait(api: &Api, track: &Track, reference: Option<&str>) -> Option<gdk::Texture> {
    let mut tried = std::collections::HashSet::new();
    let mut load = |artist: &Value| {
        if !artist["name"].as_str().is_some_and(|name| details::same(name, &track.artist)) {
            return None;
        }
        ["picture_url", "picture_small_url", "cover_url"].into_iter()
            .filter_map(|field| artist[field].as_str())
            .filter(|url| !url.is_empty() && tried.insert((*url).to_owned()))
            .find_map(|url| decode_artwork(api, url, 384).ok())
    };
    reference
        .and_then(|reference| {
            let path = if let Some(id) = reference.strip_prefix("nd:") {
                format!("/api/nd/artists/{id}")
            } else {
                format!("/api/catalog/artist/{reference}")
            };
            let value = metadata_disk::Store::new(api).and_then(|store| store.read(&metadata_disk::page_key(&path)))
                .or_else(|| api.get_with_timeout(&path, Duration::from_secs(4)).ok())?;
            load(&value["artist"])
        })
        .or_else(|| {
            let value = api.query_with_timeout(
                "/api/search",
                &[("q", &track.artist)],
                Duration::from_secs(4),
            ).ok()?;
            value["artists"].as_array()?.iter().find_map(load)
        })
}
