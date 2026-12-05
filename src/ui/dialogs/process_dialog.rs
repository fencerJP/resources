use adw::{prelude::*, subclass::prelude::*};
use gtk::glib::{self, GString};
use log::trace;

use crate::config::DEVLOPMENT_BUILD;
use crate::ui::pages::processes::process_entry::ProcessEntry;
use crate::ui::widgets::value_row::{
    ResIntegerRow, ResPercentageRow, ResSpeedRow, ResStorageRow, ResTextRow, ResTimeRow,
};
use crate::utils::i18n::i18n;

mod imp {

    use super::*;

    use gtk::CompositeTemplate;

    #[derive(Debug, CompositeTemplate, Default)]
    #[template(resource = "/org/gnome/Resources/ui/dialogs/process_dialog.ui")]
    pub struct ResProcessDialog {
        #[template_child]
        pub name: TemplateChild<gtk::Label>,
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
        pub total_cpu_time: TemplateChild<ResTimeRow>,
        #[template_child]
        pub user_cpu_time: TemplateChild<ResTimeRow>,
        #[template_child]
        pub system_cpu_time: TemplateChild<ResTimeRow>,
        #[template_child]
        pub pid: TemplateChild<ResIntegerRow>,
        #[template_child]
        pub pid_copy_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub running_since: TemplateChild<ResTextRow>,
        #[template_child]
        pub commandline: TemplateChild<ResTextRow>,
        #[template_child]
        pub commandline_copy_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub user: TemplateChild<ResTextRow>,
        #[template_child]
        pub cgroup: TemplateChild<ResTextRow>,
        #[template_child]
        pub containerized: TemplateChild<ResTextRow>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ResProcessDialog {
        const NAME: &'static str = "ResProcessDialog";
        type Type = super::ResProcessDialog;
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
        }

        // You must call `Widget`'s `init_template()` within `instance_init()`.
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ResProcessDialog {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            // Devel Profile
            if DEVLOPMENT_BUILD {
                obj.add_css_class("devel");
            }

            let pid_row = self.pid.get().downgrade();
            self.pid_copy_button.get().connect_clicked(move |button| {
                if let Some(pid) = pid_row.upgrade().and_then(|row| row.subtitle()) {
                    button.clipboard().set_text(&pid);
                }
            });

            let commandline_row = self.commandline.get().downgrade();
            self.commandline_copy_button
                .get()
                .connect_clicked(move |button| {
                    if let Some(commandline) =
                        commandline_row.upgrade().and_then(|row| row.subtitle())
                    {
                        button.clipboard().set_text(&commandline);
                    }
                });
        }
    }

    impl WidgetImpl for ResProcessDialog {}
    impl WindowImpl for ResProcessDialog {}
    impl AdwDialogImpl for ResProcessDialog {}
}

glib::wrapper! {
    pub struct ResProcessDialog(ObjectSubclass<imp::ResProcessDialog>)
        @extends gtk::Widget, adw::Dialog, gtk::Window,
        @implements gtk::Buildable, gtk::ConstraintTarget, gtk::Accessible, gtk::ShortcutManager, gtk::Root,
        gtk::Native;
}

impl Default for ResProcessDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl ResProcessDialog {
    pub fn new() -> Self {
        trace!("Creating ResProcessDialog GObject…");
        glib::Object::new::<Self>()
    }

    pub fn init<S: AsRef<str>>(&self, process: &ProcessEntry, user: S) {
        self.setup_widgets(process, user.as_ref());
    }

    pub fn setup_widgets(&self, process: &ProcessEntry, user: &str) {
        trace!("Setting up ResProcessDialog widgets…");

        let imp = self.imp();

        imp.name.set_label(&process.name());

        imp.user.set_text(Some(user));

        imp.pid.set_integer(Some(process.pid()));

        imp.running_since.set_text(process.running_since());

        let commandline_str = if process.commandline().is_empty() {
            GString::from(i18n("N/A"))
        } else {
            process.commandline()
        };

        imp.commandline.set_text(Some(&commandline_str));
        imp.commandline.set_tooltip_text(Some(&commandline_str));

        imp.cgroup.set_text(process.cgroup());
        imp.cgroup.set_tooltip_text(Some(
            &process.cgroup().unwrap_or_else(|| i18n("N/A").into()),
        ));

        imp.containerized.set_text(Some(process.containerization()));

        self.update(process);
    }

    pub fn update(&self, process: &ProcessEntry) {
        trace!("Refreshing ResProcessDialog…");

        let imp = self.imp();

        imp.cpu_usage
            .set_fraction_precise(Some(process.cpu_usage() as f64));

        imp.memory_usage
            .set_bytes(Some(process.memory_usage() as f64));

        imp.swap_usage.set_bytes(Some(process.swap_usage() as f64));

        let read_speed = process.read_speed();
        imp.drive_read_speed
            .set_bytes_per_second((read_speed != -1.0).then_some(read_speed));

        let read_total = process.read_total();
        imp.drive_read_total
            .set_bytes((read_total != -1).then_some(read_total as f64));

        let write_speed = process.write_speed();
        imp.drive_write_speed
            .set_bytes_per_second((write_speed != -1.0).then_some(write_speed));

        let write_total = process.write_total();
        imp.drive_write_total
            .set_bytes((write_total != -1).then_some(write_total as f64));

        imp.gpu_usage
            .set_fraction_precise(Some(process.gpu_usage() as f64));

        imp.vram_usage
            .set_bytes(Some(process.gpu_mem_usage() as f64));

        imp.encoder_usage
            .set_fraction_precise(Some(process.enc_usage() as f64));

        imp.decoder_usage
            .set_fraction_precise(Some(process.dec_usage() as f64));

        imp.total_cpu_time
            .set_seconds(Some(process.total_cpu_time()));

        imp.user_cpu_time.set_seconds(Some(process.user_cpu_time()));

        imp.system_cpu_time
            .set_seconds(Some(process.system_cpu_time()));
    }
}
