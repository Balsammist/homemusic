use super::*;
use gtk::{graphene, gsk, subclass::prelude::*};

// MaterialShapes paths from the approved HomeMusic reference (Android Open Source Project,
// Apache-2.0; normalized paths from Kyra Labs' AndroidX port).
const MIX_SHAPES: [&str; 7] = [
    "M0.7165 0.8729C0.6996 0.8826 0.684 0.8944 0.6698 0.908C0.6693 0.9085 0.6688 0.909 0.6683 0.9095C0.5744 1 0.4257 0.9999 0.332 0.9092C0.3037 0.8819 0.2693 0.8619 0.2316 0.8511C0.2309 0.8509 0.2302 0.8507 0.2296 0.8505C0.1042 0.8145 0.0299 0.6856 0.0616 0.5591C0.0712 0.521 0.0712 0.4812 0.0617 0.4431C0.0616 0.4424 0.0614 0.4417 0.0612 0.441C0.0298 0.3145 0.1043 0.1857 0.2297 0.1499C0.2674 0.1391 0.3019 0.1192 0.3302 0.092C0.3307 0.0915 0.3312 0.091 0.3317 0.0905C0.4256 0 0.5743 0.0001 0.668 0.0908C0.6963 0.1181 0.7307 0.1381 0.7684 0.1489C0.7691 0.1491 0.7698 0.1493 0.7704 0.1495C0.8958 0.1855 0.9701 0.3144 0.9384 0.4409C0.9288 0.479 0.9288 0.5188 0.9383 0.5569C0.9384 0.5576 0.9386 0.5583 0.9388 0.559C0.9702 0.6855 0.8957 0.8143 0.7703 0.8501C0.7515 0.8555 0.7334 0.8632 0.7165 0.8729Z",
    "M0.1464 0.1464C0.2369 0.056 0.3619 0 0.5 0C0.7761 0 1 0.2239 1 0.5C1 0.6195 1 0.7391 1 0.8586C1 0.9367 0.9367 1 0.8586 1C0.6195 1 0.3805 1 0.1414 1C0.0633 1 0 0.9367 0 0.8586C0 0.7391 0 0.6195 0 0.5C0 0.3619 0.056 0.2369 0.1464 0.1464Z",
    "M0.9121 0.9121C0.8578 0.9664 0.7828 1 0.7 1C0.5667 1 0.4333 1 0.3 1C0.1343 1 0 0.8657 0 0.7C0 0.5667 0 0.4333 0 0.3C0 0.1343 0.1343 0 0.3 0C0.4333 0 0.5667 0 0.7 0C0.8657 0 1 0.1343 1 0.3C1 0.4333 1 0.5667 1 0.7C1 0.7828 0.9664 0.8578 0.9121 0.9121Z",
    "M0.8755 0.914C0.8677 0.9211 0.8593 0.9274 0.8504 0.9331C0.8046 0.962 0.741 0.9618 0.6138 0.9614C0.4765 0.9609 0.3392 0.9605 0.202 0.9601C0.1924 0.96 0.1877 0.96 0.185 0.9599C0.0806 0.9566 0 0.8671 0.0075 0.7629C0.0077 0.7602 0.0082 0.7555 0.0091 0.746C0.0228 0.6111 0.0365 0.4762 0.0501 0.3414C0.063 0.2148 0.0694 0.1515 0.1029 0.109C0.116 0.0924 0.1318 0.0782 0.1496 0.0669C0.1954 0.038 0.259 0.0382 0.3862 0.0386C0.5235 0.0391 0.6608 0.0395 0.798 0.0399C0.8076 0.04 0.8123 0.04 0.815 0.0401C0.9194 0.0434 1 0.1329 0.9925 0.2371C0.9923 0.2398 0.9918 0.2445 0.9909 0.254C0.9772 0.3889 0.9635 0.5238 0.9499 0.6586C0.937 0.7852 0.9306 0.8485 0.8971 0.891C0.8905 0.8993 0.8833 0.907 0.8755 0.914Z",
    "M0.4995 1C0.4914 1 0.4833 0.9995 0.4752 0.9987C0.4356 0.9946 0.3976 0.9772 0.3216 0.9424C0.26 0.9142 0.1984 0.8859 0.1368 0.8577C0.0527 0.8191 0.0042 0.7298 0.0175 0.6383C0.0314 0.5436 0.0452 0.4489 0.059 0.3542C0.068 0.2928 0.1015 0.2378 0.1519 0.2017C0.2273 0.1476 0.3027 0.0936 0.3781 0.0396C0.414 0.0138 0.4572 0 0.5014 0.0001C0.5456 0.0002 0.5887 0.0141 0.6245 0.04C0.6997 0.0944 0.7749 0.1487 0.8501 0.203C0.9004 0.2393 0.9337 0.2945 0.9424 0.3559C0.9559 0.4506 0.9693 0.5454 0.9828 0.6402C0.9958 0.7317 0.9469 0.8209 0.8627 0.8591C0.801 0.8871 0.7393 0.9151 0.6775 0.9431C0.6014 0.9776 0.5634 0.9949 0.5238 0.9988C0.5157 0.9996 0.5076 1 0.4995 1Z",
    "M0.8714 0.8708C0.8105 0.9318 0.7159 0.9591 0.622 0.9186C0.6084 0.9127 0.5948 0.9069 0.5812 0.901C0.5295 0.8787 0.4709 0.8787 0.4192 0.9011C0.4058 0.907 0.3923 0.9128 0.3789 0.9186C0.1911 1 0.0005 0.8097 0.0816 0.6218C0.0874 0.6082 0.0933 0.5946 0.0992 0.581C0.1215 0.5293 0.1214 0.4707 0.099 0.419C0.0932 0.4056 0.0874 0.3921 0.0816 0.3787C0.0002 0.1909 0.1904 0.0003 0.3783 0.0814C0.3919 0.0873 0.4055 0.0931 0.4191 0.099C0.4708 0.1213 0.5295 0.1213 0.5811 0.0989C0.5946 0.093 0.608 0.0872 0.6215 0.0814C0.8093 0 0.9998 0.1903 0.9188 0.3782C0.9129 0.3918 0.907 0.4054 0.9012 0.419C0.8788 0.4707 0.8789 0.5293 0.9013 0.581C0.9071 0.5944 0.9129 0.6079 0.9188 0.6213C0.9595 0.7152 0.9322 0.8098 0.8714 0.8708Z",
    "M0.9969 0.5C0.9969 0.5179 0.9907 0.5359 0.9783 0.5504C0.953 0.5801 0.9277 0.6098 0.9024 0.6395C0.8918 0.6519 0.8854 0.6674 0.8841 0.6837C0.881 0.7226 0.8779 0.7615 0.8748 0.8004C0.8718 0.8384 0.8415 0.8687 0.8035 0.8717C0.7646 0.8748 0.7257 0.8779 0.6868 0.881C0.6705 0.8823 0.655 0.8887 0.6426 0.8993C0.6129 0.9246 0.5832 0.9499 0.5535 0.9752C0.5245 1 0.4817 1 0.4527 0.9752C0.423 0.9499 0.3933 0.9246 0.3636 0.8993C0.3511 0.8887 0.3357 0.8823 0.3194 0.881C0.2805 0.8779 0.2416 0.8748 0.2027 0.8717C0.1646 0.8687 0.1344 0.8384 0.1314 0.8004C0.1283 0.7615 0.1252 0.7226 0.1221 0.6837C0.1208 0.6674 0.1144 0.6519 0.1038 0.6395C0.0785 0.6098 0.0532 0.5801 0.0279 0.5504C0.0031 0.5214 0.0031 0.4786 0.0279 0.4496C0.0532 0.4199 0.0785 0.3902 0.1038 0.3605C0.1144 0.3481 0.1208 0.3326 0.1221 0.3163C0.1252 0.2774 0.1283 0.2385 0.1314 0.1996C0.1344 0.1616 0.1646 0.1313 0.2027 0.1283C0.2416 0.1252 0.2805 0.1221 0.3194 0.119C0.3357 0.1177 0.3511 0.1113 0.3636 0.1007C0.3933 0.0754 0.423 0.0501 0.4527 0.0248C0.4817 0 0.5245 0 0.5535 0.0248C0.5832 0.0501 0.6129 0.0754 0.6426 0.1007C0.655 0.1113 0.6705 0.1177 0.6868 0.119C0.7257 0.1221 0.7646 0.1252 0.8035 0.1283C0.8415 0.1313 0.8718 0.1616 0.8748 0.1996C0.8779 0.2385 0.881 0.2774 0.8841 0.3163C0.8854 0.3326 0.8918 0.3481 0.9024 0.3605C0.9277 0.3902 0.953 0.4199 0.9783 0.4496C0.9907 0.4641 0.9969 0.4821 0.9969 0.5Z",
];

const PILL: &str = "M0.8732 0.1268C0.9404 0.1941 0.9852 0.2838 0.9955 0.384C0.997 0.3987 0.9985 0.4134 1 0.4281C0.9994 0.5439 0.9531 0.6547 0.8713 0.7365C0.8264 0.7814 0.7814 0.8264 0.7365 0.8713C0.6547 0.9531 0.5439 0.9994 0.4281 1C0.4134 0.9985 0.3987 0.997 0.384 0.9955C0.1836 0.9749 0.0251 0.8164 0.0045 0.616C0.003 0.6013 0.0015 0.5866 0 0.5719C0.0006 0.4561 0.0469 0.3453 0.1287 0.2635C0.1736 0.2186 0.2186 0.1736 0.2635 0.1287C0.3453 0.0469 0.4561 0.0006 0.5719 0C0.5866 0.0015 0.6013 0.003 0.616 0.0045C0.7162 0.0148 0.8059 0.0596 0.8732 0.1268Z";

type Paint = dyn Fn(&gtk::Widget, &gtk::Snapshot);

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Art(pub RefCell<Option<Box<Paint>>>);

    #[glib::object_subclass]
    impl ObjectSubclass for Art {
        const NAME: &'static str = "HomeMusicHomeArt";
        type Type = super::Art;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Art {}
    impl WidgetImpl for Art {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(draw) = self.0.borrow().as_ref() {
                draw(self.obj().upcast_ref(), snapshot);
            }
        }
    }

    #[derive(Default)]
    pub struct Opening;

    #[glib::object_subclass]
    impl ObjectSubclass for Opening {
        const NAME: &'static str = "HomeMusicHomeOpening";
        type Type = super::Opening;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for Opening {}
    impl LayoutManagerImpl for Opening {
        fn request_mode(&self, _: &gtk::Widget) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(
            &self, widget: &gtk::Widget, orientation: gtk::Orientation, width: i32,
        ) -> (i32, i32, i32, i32) {
            let wave = widget.first_child().unwrap();
            let recent = widget.last_child().unwrap();
            if orientation == gtk::Orientation::Horizontal {
                let left = wave.measure(orientation, -1).0;
                let right = recent.measure(orientation, -1).0;
                return (left.max(right), 630, -1, -1);
            }
            let height = if wave.should_layout() && width >= 0 && width < 620 { 312 } else { 148 };
            (height, height, -1, -1)
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, _: i32, _: i32) {
            let wave = widget.first_child().unwrap();
            let recent = widget.last_child().unwrap();
            let allocate = |child: &gtk::Widget, x, y, w| {
                let offset = gsk::Transform::new().translate(&graphene::Point::new(x, y));
                child.allocate(w, 148, -1, Some(offset));
            };
            if !wave.should_layout() {
                allocate(&recent, 0., 0., width);
            } else if width < 620 {
                allocate(&wave, 0., 0., width);
                allocate(&recent, 0., 164., width);
            } else {
                let left = ((width - 16) as f32 * (1.23 / 2.23)).round() as i32;
                allocate(&wave, 0., 0., left);
                allocate(&recent, (left + 16) as f32, 0., width - left - 16);
            }
        }
    }
}

glib::wrapper! {
    pub struct Art(ObjectSubclass<imp::Art>)
        @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
glib::wrapper! {
    pub struct Opening(ObjectSubclass<imp::Opening>) @extends gtk::LayoutManager;
}

pub(super) fn opening(wave: &gtk::Overlay, recent: &gtk::Grid) -> gtk::Box {
    let row = vbox(0);
    row.set_widget_name("home-top");
    row.append(wave);
    row.append(recent);
    row.set_layout_manager(Some(glib::Object::new::<Opening>()));
    row
}

fn art(pictures: &[&gtk::Picture], draw: impl Fn(&gtk::Widget, &gtk::Snapshot) + 'static) -> Art {
    let art: Art = glib::Object::new();
    art.set_can_target(false);
    art.set_focusable(false);
    art.add_css_class("theme-painted");
    art.imp().0.replace(Some(Box::new(draw)));
    for picture in pictures {
        let widget = art.downgrade();
        picture.connect_paintable_notify(move |_| {
            if let Some(widget) = widget.upgrade() {
                widget.queue_draw();
            }
        });
    }
    art
}

fn picture(size: i32) -> gtk::Picture {
    let picture = gtk::Picture::new();
    picture.set_size_request(size, size);
    picture
}

pub(super) fn preview_urls(tracks: &[Track]) -> Vec<String> {
    let mut urls = Vec::new();
    let mut metadata = Vec::new();
    for track in tracks {
        for url in [&track.cover_small_url, &track.cover_url].into_iter().flatten() {
            if !url.is_empty() && !urls.contains(url) {
                urls.push(url.clone());
            }
        }
        if !track.reference.is_empty() && metadata.len() < 2 {
            metadata.push(format!("metadata:{}", track.reference));
        }
        if urls.len() >= 4 { break; }
    }
    urls.extend(metadata);
    urls
}

// The pictures are texture sources for Art and never map themselves. Load into
// a staging picture so probing the original never blanks a working fallback.
fn preview(ui: &Rc<Ui>, owner: &Art, target: &gtk::Picture, urls: &[String]) -> glib::JoinHandle<()> {
    target.set_paintable(None::<&gdk::Texture>);
    let stage = picture(target.width_request());
    let (ui, owner, target) = (Rc::downgrade(ui), owner.downgrade(), target.downgrade());
    let urls = urls.to_vec();
    glib::spawn_future_local(async move {
        let mut delay = 2;
        let mut best = urls.len();
        while best > 0 {
            for (index, url) in urls.iter().take(best).enumerate() {
                loop {
                    let Some(mapped) = owner.upgrade().map(|w| w.is_mapped()) else { return };
                    if mapped { break; }
                    glib::timeout_future(Duration::from_secs(1)).await;
                }
                let Some(app) = ui.upgrade() else { return };
                app.load_cover(url, &stage);
                drop(app);
                let key = format!("{}|{url}", Ui::cover_size(&stage));
                while stage.paintable().is_none()
                    && ui.upgrade().is_some_and(|u| u.cover_pending.borrow().contains(&key))
                {
                    glib::timeout_future(Duration::from_millis(150)).await;
                    if owner.upgrade().is_none() { return; }
                }
                if let Some(image) = stage.paintable() {
                    let Some(target) = target.upgrade() else { return };
                    target.set_paintable(Some(&image));
                    best = index;
                    break;
                }
            }
            if best == 0 { return; }
            glib::timeout_future(Duration::from_secs(delay)).await;
            delay = (delay * 3).min(300);
        }
    })
}

fn paint(
    snapshot: &gtk::Snapshot, shape: &gsk::Path, bounds: graphene::Rect,
    picture: Option<&gtk::Picture>, color: &gdk::RGBA,
) {
    if bounds.width() < 1. || bounds.height() < 1. {
        return;
    }
    snapshot.save();
    snapshot.translate(&graphene::Point::new(bounds.x(), bounds.y()));
    snapshot.scale(bounds.width(), bounds.height());
    let square = graphene::Rect::new(0., 0., 1., 1.);
    snapshot.push_fill(shape, gsk::FillRule::Winding);
    snapshot.append_color(color, &square);
    if let Some(image) = picture.and_then(|picture| picture.paintable())
        && let Ok(texture) = image.downcast::<gdk::Texture>()
    {
        let aspect = texture.width() as f32 / texture.height() as f32;
        let rectangle = bounds.width() / bounds.height();
        let width = (aspect / rectangle).max(1.);
        let height = (rectangle / aspect).max(1.);
        snapshot.append_texture(&texture, &graphene::Rect::new(
            (1. - width) / 2., (1. - height) / 2., width, height,
        ));
    } else if picture.is_some() {
        // A record remains visible even when the catalog has no artwork.
        for (radius, alpha) in [(0.46, 0.25), (0.39, 0.16), (0.32, 0.16), (0.16, 0.8), (0.04, 0.95)] {
            let disc = gsk::PathBuilder::new();
            disc.add_circle(&graphene::Point::new(0.5, 0.5), radius);
            let shade = if radius == 0.16 { 1. } else { 0. };
            snapshot.append_fill(&disc.to_path(), gsk::FillRule::Winding,
                &gdk::RGBA::new(shade, shade, shade, alpha));
        }
    }
    snapshot.pop();
    snapshot.restore();
}

#[allow(deprecated)]
fn palette(widget: &gtk::Widget, name: &str) -> gdk::RGBA {
    widget.style_context().lookup_color(name).unwrap_or_else(|| widget.color())
}

pub(super) fn mix(ui: &Rc<Ui>, index: usize, urls: &[String], size: i32) -> Art {
    let picture = picture(size);
    let source = picture.clone();
    let path = gsk::Path::parse(MIX_SHAPES[index % MIX_SHAPES.len()]).expect("Material mix shape");
    let tile = art(&[&picture], move |widget, snapshot| {
        let side = widget.width().min(widget.height()) as f32;
        let bounds = graphene::Rect::new(0., 0., side, side);
        paint(snapshot, &path, bounds, Some(&source), &palette(widget, "hm_secondary_container"));
    });
    drop(preview(ui, &tile, &picture, urls));
    tile.set_size_request(size, size);
    tile.set_widget_name("home-mix-art");
    tile
}

pub(super) fn mood(ui: &Rc<Ui>, index: usize, urls: &[String]) -> Art {
    let picture = picture(176);
    let source = picture.clone();
    let path = gsk::Path::parse(MIX_SHAPES[[1, 3, 5][index % 3]]).expect("Material mood shape");
    let tile = art(&[&picture], move |widget, snapshot| {
        let w = widget.width() as f32;
        let h = widget.height() as f32;
        let bounds = graphene::Rect::new(0., 0., w, h);
        let color = palette(widget, ["hm_tertiary_container", "hm_secondary_container",
            "hm_primary_container"][index % 3]);
        snapshot.append_color(&color, &bounds);
        let cover = graphene::Rect::new(w * 0.32, 0., w * 0.72, h);
        snapshot.push_opacity(0.84);
        paint(snapshot, &path, cover, Some(&source), &color);
        snapshot.pop();
        let dark = gdk::RGBA::new(0.035, 0.028, 0.048, 0.9);
        let clear = gdk::RGBA::new(0., 0., 0., 0.);
        snapshot.append_linear_gradient(&bounds, &graphene::Point::new(0., h),
            &graphene::Point::new(0., 0.), &[
                gsk::ColorStop::new(0., dark), gsk::ColorStop::new(0.82, clear),
            ]);
    });
    drop(preview(ui, &tile, &picture, urls));
    tile.set_size_request(192, 98);
    tile
}

#[derive(Default)]
struct WaveMotion {
    progress: f32,
    bass: f32,
    average: f32,
    phase: f32,
    last_time: i64,
}

pub(super) struct Wave {
    pub(super) widget: Art,
    covers: [gtk::Picture; 2],
    urls: RefCell<[Vec<String>; 2]>,
    loads: RefCell<[Option<glib::JoinHandle<()>>; 2]>,
    motion: Rc<RefCell<WaveMotion>>,
}

impl Wave {
    pub(super) fn new() -> Self {
        let covers = [picture(176), picture(64)];
        let sources = covers.clone();
        let pill = gsk::Path::parse(PILL).expect("Material Pill shape");
        let circle = gsk::PathBuilder::new();
        circle.add_circle(&graphene::Point::new(0.5, 0.5), 0.5);
        let circle = circle.to_path();
        let paused = outline(&pill);
        let rhythm = outline(&rhythm_path());
        let motion = Rc::new(RefCell::new(WaveMotion::default()));
        let current = motion.clone();
        let widget = art(&[&covers[0], &covers[1]], move |widget, snapshot| {
            let state = current.borrow();
            let t = state.progress * state.progress * (3. - 2. * state.progress);
            let width = widget.width() as f32;
            let height = widget.height() as f32;
            let area = (width * 0.43).min(244.);
            let idle = (area * 0.91).min(176.);
            let accent = (area * 0.30).clamp(42., 64.);
            let lerp = |from: f32, to: f32| from + (to - from) * t;
            let right = -2.;
            let y = lerp(-16., -2.);
            let w = lerp(idle, area);
            let h = lerp(idle, height + 4.);
            let x = width - right - w;
            let pulse = state.bass * 0.052;
            // The card clips the right edge. Extend the cover there in every
            // frame so two independently antialiased outlines cannot leave a seam.
            let path = gsk::PathBuilder::new();
            path.move_to(1., 1.);
            for ((a, b), (c, d)) in paused[32..=96].iter().zip(&rhythm[32..=96]) {
                let bend = (d * 10. - state.phase).sin() * pulse
                    * (1. - c * 2.).max(0.) * (std::f32::consts::PI * d).sin();
                path.line_to(lerp(*a, c + bend), lerp(*b, *d));
            }
            path.line_to(1., 0.);
            path.close();
            let path = path.to_path();
            paint(snapshot, &path, graphene::Rect::new(x - lerp(8., 7.), y + lerp(8., 0.), w, h),
                None, &palette(widget, "hm_home_wave_shadow"));
            paint(snapshot, &path, graphene::Rect::new(x, y, w, h), Some(&sources[0]),
                &palette(widget, "hm_tertiary_container"));
            let second_right = lerp(2., area - 32.);
            let second_bottom = lerp(2., 8.);
            paint(snapshot, &circle, graphene::Rect::new(
                width - second_right - accent, height - second_bottom - accent, accent, accent,
            ), Some(&sources[1]), &palette(widget, "hm_secondary_container"));
        });
        widget.set_widget_name("home-wave-art");
        Self { widget, covers, urls: RefCell::default(), loads: RefCell::default(), motion }
    }

    pub(super) fn probe(&self) -> Value {
        let motion = self.motion.borrow();
        json!({"progress": motion.progress, "bass": motion.bass,
            "loaded": self.covers.each_ref().map(|p| p.paintable().is_some()),
            "covers": self.urls.borrow().each_ref().map(|url| !url.is_empty())})
    }

    pub(super) fn update(&self, ui: &Rc<Ui>, active: bool, animated: bool, spectrum: [f64; 7]) -> bool {
        if !self.widget.is_mapped() {
            return false;
        }
        {
            let active_session = ui.personal_wave_active();
            let saved = ui.suspended_wave.borrow();
            let current = ui.current.borrow();
            let queue = ui.queue.borrow();
            let tracks = [current.as_ref(), queue.get(ui.index.get().saturating_add(1))];
            let mut urls = self.urls.borrow_mut();
            for (i, ((track, picture), previous)) in tracks.into_iter().zip(&self.covers).zip(urls.iter_mut()).enumerate() {
                let next = if active_session {
                    track.map(|t| preview_urls(std::slice::from_ref(t))).unwrap_or_default()
                } else {
                    saved["covers"][i].as_array().into_iter().flatten()
                        .filter_map(|url| url.as_str().map(str::to_owned)).collect()
                };
                if *previous != next {
                    let mut loads = self.loads.borrow_mut();
                    if let Some(old) = loads[i].take() { old.abort(); }
                    loads[i] = Some(preview(ui, &self.widget, picture, &next));
                    *previous = next;
                }
            }
        }
        let mut state = self.motion.borrow_mut();
        let now = glib::monotonic_time();
        let elapsed = ((now - state.last_time) as f32 / 1_000_000.).max(0.);
        let elapsed = if elapsed > 0.1 { 1. / 60. } else { elapsed.min(0.05) };
        state.last_time = now;
        let target = if active { 1. } else { 0. };
        let previous = state.progress;
        state.progress = if animated {
            let step = elapsed / 0.29;
            if active { (previous + step).min(1.) } else { (previous - step).max(0.) }
        } else {
            target
        };
        let previous_bass = state.bass;
        if active && animated {
            let bass = (spectrum[0] * 0.6 + spectrum[1] * 0.4) as f32;
            state.average += (bass - state.average) * (elapsed * 2.5);
            let onset = ((bass - state.average) * 2.5).clamp(0., 1.);
            state.bass += (onset - state.bass) * (elapsed * 11.);
            state.phase = (state.phase + elapsed * (1.2 + 5. * state.bass)) % std::f32::consts::TAU;
        } else {
            state.bass = 0.;
            state.average = 0.;
        }
        if previous != state.progress || state.bass > 0.002 || previous_bass > 0.002 {
            self.widget.queue_draw();
        }
        state.progress != target
    }
}

fn rhythm_path() -> gsk::Path {
    gsk::Path::parse("M.2 0H1V1H.23C.09 1 .03 .82 .08 .68C.16 .53 .10 .47 .07 .36C0 .23 .05 .03 .2 0Z")
        .expect("Rhythm shape")
}

// Match the two closed contours along rays from their common center. This keeps
// correspondences stable between the diagonal Pill and the full-height cover.
fn outline(path: &gsk::Path) -> Vec<(f32, f32)> {
    let measure = gsk::PathMeasure::new(path);
    let n = 192;
    let perimeter: Vec<_> = (0..n).filter_map(|i| {
        measure.point(measure.length() * i as f32 / n as f32).map(|p| p.position(path))
    }).collect();
    (0..128).map(|i| {
        let angle = std::f32::consts::TAU * i as f32 / 128.;
        let (dy, dx) = angle.sin_cos();
        let radius = perimeter.iter().zip(perimeter.iter().cycle().skip(1)).find_map(|(a, b)| {
            let (x, y) = (a.x() - 0.5, a.y() - 0.5);
            let (ex, ey) = (b.x() - a.x(), b.y() - a.y());
            let divisor = dx * ey - dy * ex;
            if divisor.abs() < 0.00001 { return None; }
            let along = (x * dy - y * dx) / divisor;
            let radius = (x * ey - y * ex) / divisor;
            ((0. ..=1.).contains(&along) && radius >= 0.).then_some(radius)
        }).unwrap_or(0.5);
        (0.5 + radius * dx, 0.5 + radius * dy)
    }).collect()
}
