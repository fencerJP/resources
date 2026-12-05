use crate::config::DEVLOPMENT_BUILD;
use crate::ui::icon_is_symbolic;
use crate::ui::pages::applications::application_entry::ApplicationEntry;
use crate::ui::widgets::value_row::{
    ResIntegerRow, ResPercentageRow, ResSpeedRow, ResStorageRow, ResTextRow,
};
use adw::{prelude::*, subclass::prelude::*};
use gtk::glib;
use log::trace;

mod imp {

    use super::*;

    use gtk::CompositeTemplate;

    #[derive(Debug, CompositeTemplate, Default)]
    #[template(resource = "/org/gnome/Resources/ui/dialogs/app_dialog.ui")]
    pub struct ResAppDialog {
        #[template_child]
        pub icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub name: TemplateChild<gtk::Label>,
        #[template_child]
        pub description: TemplateChild<gtk::Label>,
        #[template_child]
        pub cpu_usage: TemplateChild<ResPercentageRow>,
        #[template_child]
        pub memory_usage: TemplateChild<ResStorageRow>,
        #[template_child]
        pub swap_usage: TemplateChild<ResStorageRow>,
        #[template_child]
        pub drive_read_speed: TemplateChild<ResSpeedRow>,
        #[template_child]
        pub drive_read_total: TemplateChild<ResStorageRow>,
        #[template_child]
        pub drive_write_speed: TemplateChild<ResSpeedRow>,
        #[template_child]
        pub drive_write_total: TemplateChild<ResStorageRow>,
        #[template_child]
        pub gpu_usage: TemplateChild<ResPercentageRow>,
        #[template_child]
        pub vram_usage: TemplateChild<ResStorageRow>,
        #[template_child]
        pub encoder_usage: TemplateChild<ResPercentageRow>,
        #[template_child]
        pub decoder_usage: TemplateChild<ResPercentageRow>,
        #[template_child]
        pub id: TemplateChild<ResTextRow>,
        #[template_child]
        pub running_since: TemplateChild<ResTextRow>,
        #[template_child]
        pub processes_amount: TemplateChild<ResIntegerRow>,
        #[template_child]
        pub containerized: TemplateChild<ResTextRow>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ResAppDialog {
        const NAME: &'static str = "ResAppDialog";
        type Type = super::ResAppDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
        }

        // You must call `Widget`'s `init_template()` within `instance_init()`.
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ResAppDialog {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            // Devel Profile
            if DEVLOPMENT_BUILD {
                obj.add_css_class("devel");
            }
        }
    }

    impl WidgetImpl for ResAppDialog {}
    impl WindowImpl for ResAppDialog {}
    impl AdwDialogImpl for ResAppDialog {}
}

glib::wrapper! {
    pub struct ResAppDialog(ObjectSubclass<imp::ResAppDialog>)
        @extends gtk::Widget, adw::Dialog, gtk::Window,
        @implements gtk::Buildable, gtk::ConstraintTarget, gtk::Accessible, gtk::ShortcutManager, gtk::Root,
        gtk::Native;
}

impl Default for ResAppDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl ResAppDialog {
    pub fn new() -> Self {
        trace!("Creating ResAppDialog GObject…");

        glib::Object::new::<Self>()
    }

    pub fn init(&self, app: &ApplicationEntry) {
        self.setup_widgets(app);
    }

    pub fn setup_widgets(&self, app: &ApplicationEntry) {
        trace!("Setting up ResAppDialog widgets…");

        let imp = self.imp();

        let icon = app.icon();

        if icon_is_symbolic(&icon) {
            imp.icon.set_pixel_size(imp.icon.pixel_size() / 2);
            imp.icon.set_css_classes(&["big-bubble"]);
        } else {
            imp.icon.set_css_classes(&["icon-dropshadow"]);
        }

        imp.icon.set_from_gicon(&icon);

        imp.name.set_label(&app.name());

        if let Some(description) = &app.description() {
            imp.description.set_label(description);
        } else {
            imp.description.set_visible(false);
        }

        if let Some(id) = &app.id() {
            imp.id.set_text(Some(id));
        } else {
            imp.id.set_visible(false);
        }

        imp.running_since.set_text(app.running_since());

        imp.containerized.set_text(Some(app.containerization()));

        self.update(app);
    }

    pub fn update(&self, app: &ApplicationEntry) {
        trace!("Refreshing ResAppDialog…");

        let imp = self.imp();

        imp.cpu_usage
            .set_fraction_precise(Some(app.cpu_usage() as f64));

        imp.memory_usage.set_bytes(Some(app.memory_usage() as f64));

        imp.swap_usage.set_bytes(Some(app.swap_usage() as f64));

        imp.drive_read_speed
            .set_bytes_per_second(Some(app.read_speed()));

        imp.drive_read_total
            .set_bytes(Some(app.read_total() as f64));

        imp.drive_write_speed
            .set_bytes_per_second(Some(app.write_speed()));

        imp.drive_write_total
            .set_bytes(Some(app.write_total() as f64));

        imp.gpu_usage
            .set_fraction_precise(Some(app.gpu_usage() as f64));

        imp.vram_usage.set_bytes(Some(app.gpu_mem_usage() as f64));

        imp.encoder_usage
            .set_fraction_precise(Some(app.enc_usage() as f64));

        imp.decoder_usage
            .set_fraction_precise(Some(app.dec_usage() as f64));

        imp.processes_amount
            .set_integer(Some(app.running_processes()));
    }
}
