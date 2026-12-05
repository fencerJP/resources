use crate::config::DEVLOPMENT_BUILD;
use crate::devices::gpu::{Gpu, GpuData, PowerState};
use crate::ui::gpu_npu_usage_string;
use crate::ui::widgets::stack_sidebar_item::UsageLabels;
use crate::ui::widgets::value_row::{ResFrequencyRow, ResPowerRow, ResTextRow};
use crate::utils::i18n::i18n;
use crate::utils::units::convert_fraction;
use adw::{prelude::*, subclass::prelude::*};
use gtk::glib::{self};
use log::trace;
use process_data::gpu_usage::GpuIdentifier;

pub const TAB_ID_PREFIX: &str = "gpu";

mod imp {
    use std::cell::{Cell, RefCell};

    use crate::ui::{
        pages::GPU_PRIMARY_ORD,
        widgets::{
            double_graph_box::ResDoubleGraphBox, graph_box::ResGraphBox,
            stack_sidebar_item::UsageLabels,
        },
    };

    use super::*;

    use gtk::{
        CompositeTemplate,
        gio::{Icon, ThemedIcon},
        glib::{ParamSpec, Properties, Value},
    };

    #[derive(CompositeTemplate, Properties)]
    #[template(resource = "/org/gnome/Resources/ui/pages/gpu.ui")]
    #[properties(wrapper_type = super::ResGPU)]
    pub struct ResGPU {
        #[template_child]
        pub gpu_usage: TemplateChild<ResGraphBox>,
        #[template_child]
        pub encode_decode_usage: TemplateChild<ResDoubleGraphBox>,
        #[template_child]
        pub encode_decode_combined_usage: TemplateChild<ResGraphBox>,
        #[template_child]
        pub vram_usage: TemplateChild<ResGraphBox>,
        #[template_child]
        pub gtt_usage: TemplateChild<ResGraphBox>,
        #[template_child]
        pub temperature: TemplateChild<ResGraphBox>,
        #[template_child]
        pub power_usage: TemplateChild<ResPowerRow>,
        #[template_child]
        pub gpu_clockspeed: TemplateChild<ResFrequencyRow>,
        #[template_child]
        pub vram_clockspeed: TemplateChild<ResFrequencyRow>,
        #[template_child]
        pub manufacturer: TemplateChild<ResTextRow>,
        #[template_child]
        pub pci_slot: TemplateChild<ResTextRow>,
        #[template_child]
        pub driver_used: TemplateChild<ResTextRow>,
        #[template_child]
        pub max_power_cap: TemplateChild<ResPowerRow>,
        #[template_child]
        pub link: TemplateChild<ResTextRow>,

        #[property(get)]
        uses_meter: Cell<bool>,

        #[property(get)]
        main_graph_color: glib::Bytes,

        #[property(get)]
        icon: RefCell<Icon>,

        #[property(get, set)]
        usage: Cell<f64>,

        #[property(get = Self::tab_name, set = Self::set_tab_name, type = glib::GString)]
        tab_name: Cell<glib::GString>,

        #[property(get = Self::tab_detail_string, set = Self::set_tab_detail_string, type = glib::GString)]
        tab_detail_string: Cell<glib::GString>,

        #[property(get, set, type = UsageLabels)]
        tab_usage_labels: RefCell<UsageLabels>,

        #[property(get = Self::tab_id, set = Self::set_tab_id, type = glib::GString)]
        tab_id: Cell<glib::GString>,

        #[property(get)]
        graph_locked_max_y: Cell<bool>,

        #[property(get)]
        primary_ord: Cell<u32>,

        #[property(get, set)]
        secondary_ord: Cell<u32>,
    }

    impl ResGPU {
        gstring_getter_setter!(tab_name, tab_detail_string, tab_id);
    }

    impl Default for ResGPU {
        fn default() -> Self {
            Self {
                gpu_usage: Default::default(),
                encode_decode_usage: Default::default(),
                encode_decode_combined_usage: Default::default(),
                vram_usage: Default::default(),
                gtt_usage: Default::default(),
                temperature: Default::default(),
                power_usage: Default::default(),
                gpu_clockspeed: Default::default(),
                vram_clockspeed: Default::default(),
                manufacturer: Default::default(),
                pci_slot: Default::default(),
                driver_used: Default::default(),
                max_power_cap: Default::default(),
                link: Default::default(),
                uses_meter: Cell::new(true),
                main_graph_color: glib::Bytes::from_static(&super::ResGPU::MAIN_GRAPH_COLOR),
                icon: RefCell::new(ThemedIcon::new("gpu-symbolic").into()),
                usage: Default::default(),
                tab_name: Cell::new(glib::GString::from(i18n("GPU"))),
                tab_detail_string: Cell::new(glib::GString::new()),
                tab_usage_labels: Default::default(),
                tab_id: Cell::new(glib::GString::new()),
                graph_locked_max_y: Cell::new(true),
                primary_ord: Cell::new(GPU_PRIMARY_ORD),
                secondary_ord: Default::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ResGPU {
        const NAME: &'static str = "ResGPU";
        type Type = super::ResGPU;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
        }

        // You must call `Widget`'s `init_template()` within `instance_init()`.
        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ResGPU {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            // Devel Profile
            if DEVLOPMENT_BUILD {
                obj.add_css_class("devel");
            }
        }

        fn properties() -> &'static [ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &Value, pspec: &ParamSpec) {
            self.derived_set_property(id, value, pspec);
        }

        fn property(&self, id: usize, pspec: &ParamSpec) -> Value {
            self.derived_property(id, pspec)
        }
    }

    impl WidgetImpl for ResGPU {}
    impl BinImpl for ResGPU {}
}

glib::wrapper! {
    pub struct ResGPU(ObjectSubclass<imp::ResGPU>)
        @extends gtk::Widget, adw::Bin,
        @implements gtk::Buildable, gtk::ConstraintTarget, gtk::Accessible;
}

impl Default for ResGPU {
    fn default() -> Self {
        Self::new()
    }
}

impl ResGPU {
    const MAIN_GRAPH_COLOR: [u8; 3] = [0xed, 0x33, 0x3b];

    pub fn new() -> Self {
        trace!("Creating ResGPU GObject…");

        glib::Object::new::<Self>()
    }

    pub fn init(&self, gpu: &Gpu, secondary_ord: u32) {
        self.set_secondary_ord(secondary_ord);
        self.setup_widgets(gpu);
    }

    pub fn setup_widgets(&self, gpu: &Gpu) {
        trace!(
            "Setting up ResGPU ({}, {}) widgets…",
            self.tab_detail_string(),
            gpu.gpu_identifier()
        );

        let imp = self.imp();

        let tab_id = format!("{}-{}", TAB_ID_PREFIX, gpu.gpu_identifier());
        imp.set_tab_id(&tab_id);

        imp.gpu_usage.set_title_label(&i18n("Total Usage"));
        imp.gpu_usage.graph().set_graph_color(
            Self::MAIN_GRAPH_COLOR[0],
            Self::MAIN_GRAPH_COLOR[1],
            Self::MAIN_GRAPH_COLOR[2],
        );

        imp.encode_decode_combined_usage
            .set_title_label(&i18n("Video Encoder/Decoder Usage"));
        imp.encode_decode_combined_usage
            .graph()
            .set_graph_color(0xe0, 0x1b, 0x24);

        imp.encode_decode_usage
            .set_start_title_label(&i18n("Video Encoder Usage"));
        imp.encode_decode_usage
            .start_graph()
            .set_graph_color(0xe0, 0x1b, 0x24);
        imp.encode_decode_usage
            .set_end_title_label(&i18n("Video Decoder Usage"));
        imp.encode_decode_usage
            .end_graph()
            .set_graph_color(0xe0, 0x1b, 0x24);

        imp.vram_usage.set_title_label(&i18n("Video Memory Usage"));
        imp.vram_usage.graph().set_graph_color(0xc0, 0x1c, 0x28);
        imp.gtt_usage.set_title_label(&i18n("GTT Memory Usage"));
        imp.gtt_usage.graph().set_graph_color(0xc0, 0x1c, 0x28);

        imp.temperature.set_title_label(&i18n("Temperature"));
        imp.temperature.graph().set_graph_color(0xa5, 0x1d, 0x2d);
        imp.temperature.graph().set_locked_max_y(None);

        imp.manufacturer.set_text(
            gpu.get_vendor()
                .ok()
                .map(|vendor| vendor.name().to_string()),
        );

        let pci_slot = match gpu.gpu_identifier() {
            GpuIdentifier::PciSlot(pci_slot) => Some(pci_slot.to_string()),
            GpuIdentifier::Enumerator(_) => None,
        };
        imp.pci_slot.set_text(pci_slot);

        imp.driver_used.set_text(Some(gpu.driver()));

        if gpu.combined_media_engine().unwrap_or_default() {
            imp.encode_decode_combined_usage.set_visible(true);
            imp.encode_decode_usage.set_visible(false);
        } else {
            imp.encode_decode_combined_usage.set_visible(false);
            imp.encode_decode_usage.set_visible(true);
        }

        if let Ok(model_name) = gpu.name() {
            imp.set_tab_detail_string(&model_name);
        }
    }

    pub fn refresh_page(&self, gpu_data: &GpuData) {
        trace!(
            "Refreshing ResGPU ({}, {})…",
            self.tab_detail_string(),
            gpu_data.gpu_identifier
        );

        let imp = self.imp();

        let GpuData {
            gpu_identifier: _,
            usage_fraction,
            encode_fraction,
            decode_fraction,
            total_vram,
            used_vram,
            used_gtt_mem,
            total_gtt_mem,
            is_apu: _,
            clock_speed,
            vram_speed,
            temperature,
            power_usage,
            power_cap,
            power_cap_max,
            link,
            nvidia: _,
            power_state,
        } = gpu_data;

        let power_state = power_state.unwrap_or_default();

        imp.gpu_usage.add_fraction_point(*usage_fraction);

        // encode_fraction could be the combined usage of encoder and decoder for Intel GPUs and newer AMD GPUs
        if let Some(encode_fraction) = encode_fraction {
            imp.encode_decode_usage
                .start_graph()
                .push_data_point(*encode_fraction);
            imp.encode_decode_usage
                .set_start_subtitle(&convert_fraction(*encode_fraction, true));

            imp.encode_decode_combined_usage
                .graph()
                .push_data_point(*encode_fraction);
            imp.encode_decode_combined_usage
                .set_subtitle(&convert_fraction(*encode_fraction, true));
        } else {
            imp.encode_decode_usage.start_graph().push_data_point(0.0);
            imp.encode_decode_usage.set_start_subtitle(&i18n("N/A"));

            imp.encode_decode_combined_usage.graph().set_visible(false);
            imp.encode_decode_combined_usage.set_subtitle(&i18n("N/A"));
        }

        if let Some(decode_fraction) = decode_fraction {
            imp.encode_decode_usage
                .end_graph()
                .push_data_point(*decode_fraction);
            imp.encode_decode_usage
                .set_end_subtitle(&convert_fraction(*decode_fraction, true));
        } else {
            imp.encode_decode_usage.end_graph().push_data_point(0.0);
            imp.encode_decode_usage.set_end_subtitle(&i18n("N/A"));
        }

        // only turn enc and dec graphs invisible if both of them are None, otherwise only one of them might show a
        // graph and that'd look odd
        imp.encode_decode_usage
            .start_graph()
            .set_visible(encode_fraction.is_some() || decode_fraction.is_some());
        imp.encode_decode_usage
            .end_graph()
            .set_visible(encode_fraction.is_some() || decode_fraction.is_some());

        imp.vram_usage.add_storage_point(*used_vram, *total_vram);

        imp.gtt_usage.add_storage_point(*used_gtt_mem, *total_gtt_mem);

        imp.power_usage.set_watts_with_cap(*power_usage, *power_cap);

        if power_state != PowerState::Unknown
            && let Some(subtitle) = imp.power_usage.subtitle()
        {
            imp.power_usage
                .set_subtitle(&format!("{subtitle} ({power_state})"));
        }

        imp.gpu_clockspeed.set_hertz(*clock_speed);

        imp.vram_clockspeed.set_hertz(*vram_speed);

        imp.max_power_cap.set_watts(*power_cap_max);
        imp.temperature.add_temperature_point(*temperature);

        imp.link.set_text(link.as_ref().map(ToString::to_string));

        self.set_property("usage", usage_fraction.unwrap_or(0.0));

        if power_state == PowerState::Suspended {
            self.set_tab_usage_labels(UsageLabels::single_without_icon(
                power_state.to_string(),
            ));
        } else {
            let mut tab_usage_labels = gpu_npu_usage_string(
                *usage_fraction,
                *used_vram,
                *total_vram,
                *temperature,
            );

            if let (Some(used_gtt_mem), Some(total_gtt_mem)) =
                (*used_gtt_mem, *total_gtt_mem)
            {
                tab_usage_labels.add_with_icon(
                    "memory-symbolic",
                    i18n("GTT Memory Usage"),
                    convert_fraction(
                        used_gtt_mem as f64 / total_gtt_mem as f64,
                        true,
                    ),
                );
            } else if let Some(used_gtt_mem) = *used_gtt_mem {
                tab_usage_labels.add_with_icon(
                    "memory-symbolic",
                    i18n("GTT Memory Usage"),
                    crate::utils::units::convert_storage(used_gtt_mem as f64, true),
                );
            }

            self.set_tab_usage_labels(tab_usage_labels);
        }
    }
}
