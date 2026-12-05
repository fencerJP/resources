use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::{prelude::*, subclass::prelude::*};
use gtk::{
    CompositeTemplate,
    gio::{Icon, ThemedIcon},
    glib::{self, ParamSpec, Properties, Value},
};
use log::trace;
use process_data::gpu_usage::{GpuIdentifier, GpuUsageStats};

use crate::config::DEVLOPMENT_BUILD;
use crate::devices::app::AppsContext;
use crate::devices::gpu::{Gpu, GpuData};
use crate::devices::llama_probe::{LlamaModelTelemetry, LlamaProbeSnapshot};
use crate::ui::pages::VRAM_ANALYSIS_PRIMARY_ORD;
use crate::ui::widgets::graph_box::ResGraphBox;
use crate::ui::widgets::stack_sidebar_item::UsageLabels;
use crate::utils::i18n::i18n;
use crate::utils::units::{convert_fraction, convert_storage};

pub const TAB_ID: &str = "vram-analysis";

#[derive(Clone, Debug)]
pub struct BarSegment {
    pub label: String,
    pub bytes: u64,
    pub color: (f64, f64, f64),
}

pub struct DeviceAnalysisWidgets {
    pub gpu_index: usize,
    pub gpu_identifier: GpuIdentifier,
    pub short_device_tag: String,
    pub full_device_title: String,
    pub is_apu: bool,
    pub group: adw::PreferencesGroup,
    pub vram_graph: ResGraphBox,
    pub gtt_graph: ResGraphBox,
    pub category_summary_label: gtk::Label,
    pub category_drawing_area: gtk::DrawingArea,
    pub category_segments: Rc<RefCell<Vec<BarSegment>>>,
    pub category_total: Rc<Cell<u64>>,
    pub category_legend: gtk::FlowBox,
}

mod imp {
    use super::*;

    #[derive(CompositeTemplate, Properties)]
    #[template(resource = "/org/gnome/Resources/ui/pages/vram_analysis.ui")]
    #[properties(wrapper_type = super::ResVramAnalysis)]
    pub struct ResVramAnalysis {
        #[template_child]
        pub devices_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub llm_inspector_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub llm_inspector_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub processes_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub processes_list: TemplateChild<gtk::ListBox>,

        pub device_widgets: RefCell<Vec<DeviceAnalysisWidgets>>,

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

    impl ResVramAnalysis {
        gstring_getter_setter!(tab_name, tab_detail_string, tab_id);
    }

    impl Default for ResVramAnalysis {
        fn default() -> Self {
            Self {
                devices_box: Default::default(),
                llm_inspector_group: Default::default(),
                llm_inspector_box: Default::default(),
                processes_group: Default::default(),
                processes_list: Default::default(),
                device_widgets: Default::default(),
                uses_meter: Cell::new(true),
                main_graph_color: glib::Bytes::from_static(
                    &super::ResVramAnalysis::MAIN_GRAPH_COLOR,
                ),
                icon: RefCell::new(ThemedIcon::new("gpu-symbolic").into()),
                usage: Default::default(),
                tab_name: Cell::new(glib::GString::from(i18n("VRAM Analysis"))),
                tab_detail_string: Cell::new(glib::GString::new()),
                tab_usage_labels: Default::default(),
                tab_id: Cell::new(glib::GString::from(TAB_ID)),
                graph_locked_max_y: Cell::new(true),
                primary_ord: Cell::new(VRAM_ANALYSIS_PRIMARY_ORD),
                secondary_ord: Default::default(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ResVramAnalysis {
        const NAME: &'static str = "ResVramAnalysis";
        type Type = super::ResVramAnalysis;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ResVramAnalysis {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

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

    impl WidgetImpl for ResVramAnalysis {}
    impl BinImpl for ResVramAnalysis {}
}

glib::wrapper! {
    pub struct ResVramAnalysis(ObjectSubclass<imp::ResVramAnalysis>)
        @extends gtk::Widget, adw::Bin,
        @implements gtk::Buildable, gtk::ConstraintTarget, gtk::Accessible;
}

impl Default for ResVramAnalysis {
    fn default() -> Self {
        Self::new()
    }
}

fn category_color(category: &str) -> (f64, f64, f64) {
    match category {
        "LLM" => (0.75, 0.38, 0.80),          // Magenta #c061cb
        "AI" => (0.57, 0.25, 0.67),           // Purple #9141ac
        "Compute" => (0.90, 0.38, 0.00),      // Orange #e66100
        "3D/Game" => (0.88, 0.11, 0.14),      // Red #e01b24
        "Video" => (0.96, 0.76, 0.07),        // Yellow #f5c211
        "Compositor" => (0.21, 0.52, 0.89),   // Blue #3584e4
        "Browser" => (0.18, 0.76, 0.49),      // Green #2ec27e
        "System/App" => (0.11, 0.44, 0.85),   // Teal/Blue #1c71d8
        "Unattributed" => (0.47, 0.46, 0.48), // Slate #77767b
        _ => (0.50, 0.50, 0.50),
    }
}

fn device_accent_rgb(gpu_index: usize, driver: &str) -> [u8; 3] {
    if driver == "nvidia" {
        [0x2e, 0xc2, 0x7e] // NVIDIA emerald green
    } else if driver == "amdgpu" {
        [0xe0, 0x1b, 0x24] // AMD crimson
    } else if gpu_index % 2 == 0 {
        [0x35, 0x84, 0xe4]
    } else {
        [0xc0, 0x61, 0xcb]
    }
}

fn setup_segmented_bar_drawing(
    drawing_area: &gtk::DrawingArea,
    segments: Rc<RefCell<Vec<BarSegment>>>,
    total_cap: Rc<Cell<u64>>,
) {
    drawing_area.set_draw_func(move |_area, cr, width, height| {
        let w = f64::from(width);
        let h = f64::from(height);
        let radius = (h / 2.0).min(6.0);

        // Rounded clip path
        cr.new_sub_path();
        cr.arc(w - radius, radius, radius, -std::f64::consts::FRAC_PI_2, 0.0);
        cr.arc(w - radius, h - radius, radius, 0.0, std::f64::consts::FRAC_PI_2);
        cr.arc(radius, h - radius, radius, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
        cr.arc(
            radius,
            radius,
            radius,
            std::f64::consts::PI,
            3.0 * std::f64::consts::FRAC_PI_2,
        );
        cr.close_path();
        cr.clip();

        // Subtle background track (Free capacity)
        cr.set_source_rgba(0.5, 0.5, 0.5, 0.18);
        cr.rectangle(0.0, 0.0, w, h);
        let _ = cr.fill();

        let cap = total_cap.get();
        if cap == 0 {
            return;
        }

        let segs = segments.borrow();
        let mut x = 0.0;
        for seg in segs.iter() {
            if seg.bytes == 0 {
                continue;
            }
            let frac = (seg.bytes as f64 / cap as f64).clamp(0.0, 1.0);
            let seg_w = (frac * w).max(2.0).min(w - x);
            if seg_w <= 0.0 {
                continue;
            }
            cr.set_source_rgb(seg.color.0, seg.color.1, seg.color.2);
            cr.rectangle(x, 0.0, seg_w, h);
            let _ = cr.fill();
            x += seg_w;
        }
    });
}

fn populate_legend_flowbox(flowbox: &gtk::FlowBox, segments: &[BarSegment], free_bytes: Option<u64>) {
    while let Some(child) = flowbox.first_child() {
        flowbox.remove(&child);
    }

    for seg in segments {
        if seg.bytes == 0 {
            continue;
        }
        let item_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let dot = gtk::DrawingArea::new();
        dot.set_content_width(10);
        dot.set_content_height(10);
        dot.set_valign(gtk::Align::Center);
        let color = seg.color;
        dot.set_draw_func(move |_, cr, w, h| {
            let r = f64::from(w.min(h)) / 2.0;
            cr.arc(f64::from(w) / 2.0, f64::from(h) / 2.0, r, 0.0, 2.0 * std::f64::consts::PI);
            cr.set_source_rgb(color.0, color.1, color.2);
            let _ = cr.fill();
        });

        let lbl = gtk::Label::new(Some(&format!(
            "{}: {}",
            seg.label,
            convert_storage(seg.bytes as f64, false)
        )));
        lbl.add_css_class("caption");
        item_box.append(&dot);
        item_box.append(&lbl);
        flowbox.append(&item_box);
    }

    if let Some(free) = free_bytes {
        let item_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let dot = gtk::DrawingArea::new();
        dot.set_content_width(10);
        dot.set_content_height(10);
        dot.set_valign(gtk::Align::Center);
        dot.set_draw_func(move |_, cr, w, h| {
            let r = f64::from(w.min(h)) / 2.0;
            cr.arc(f64::from(w) / 2.0, f64::from(h) / 2.0, r, 0.0, 2.0 * std::f64::consts::PI);
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.35);
            let _ = cr.fill();
        });
        let lbl = gtk::Label::new(Some(&format!(
            "Free: {}",
            convert_storage(free as f64, false)
        )));
        lbl.add_css_class("caption");
        lbl.add_css_class("dim-label");
        item_box.append(&dot);
        item_box.append(&lbl);
        flowbox.append(&item_box);
    }
}

impl ResVramAnalysis {
    const MAIN_GRAPH_COLOR: [u8; 3] = [0xc0, 0x61, 0xcb];

    pub fn new() -> Self {
        trace!("Creating ResVramAnalysis GObject…");
        glib::Object::new::<Self>()
    }

    pub fn init(&self, gpus: &[Gpu]) {
        let imp = self.imp();

        while let Some(child) = imp.devices_box.first_child() {
            imp.devices_box.remove(&child);
        }

        let mut widgets_vec = Vec::with_capacity(gpus.len());

        for (i, gpu) in gpus.iter().enumerate() {
            let gpu_num = i + 1;
            let gpu_name = gpu.name().unwrap_or_else(|_| i18n("GPU"));
            let identifier = gpu.gpu_identifier();
            let driver = gpu.driver();
            let is_apu = gpu.is_apu();

            let short_device_tag = format!("GPU {gpu_num} · {gpu_name} ({identifier})");
            let mem_arch = if is_apu {
                "Unified Memory / APU (Carveout VRAM + GTT System Pool)"
            } else {
                "Discrete GPU (Dedicated VRAM)"
            };
            let full_device_title = format!("GPU {gpu_num} — {gpu_name}");
            let desc = format!("PCI Slot: {identifier} · Driver: {driver} · {mem_arch}");

            let group = adw::PreferencesGroup::new();
            group.set_title(&full_device_title);
            group.set_description(Some(&desc));

            let accent = device_accent_rgb(i, driver);

            let vram_graph = ResGraphBox::new();
            let vram_title = if is_apu {
                format!("GPU {gpu_num} · Carveout Video Memory (VRAM)")
            } else {
                format!("GPU {gpu_num} · Dedicated Video Memory (VRAM)")
            };
            vram_graph.set_title_label(&vram_title);
            vram_graph
                .graph()
                .set_graph_color(accent[0], accent[1], accent[2]);
            group.add(&vram_graph);

            let gtt_graph = ResGraphBox::new();
            let gtt_title = if is_apu {
                format!("GPU {gpu_num} · Unified GPU Memory Pool (GTT)")
            } else {
                format!("GPU {gpu_num} · Shared System RAM Spill (GTT)")
            };
            gtt_graph.set_title_label(&gtt_title);
            gtt_graph.graph().set_graph_color(0xff, 0x78, 0x00);
            gtt_graph.set_visible(gpu.total_gtt_mem().unwrap_or(0) > 0);
            group.add(&gtt_graph);

            // Category stacked bar row
            let cat_row = adw::PreferencesRow::new();
            cat_row.set_activatable(false);
            let cat_vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
            cat_vbox.set_margin_top(12);
            cat_vbox.set_margin_bottom(12);
            cat_vbox.set_margin_start(14);
            cat_vbox.set_margin_end(14);

            let header_hbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let cat_title = gtk::Label::new(Some(&format!(
                "GPU {gpu_num} Memory Breakdown by Workload Category"
            )));
            cat_title.add_css_class("heading");
            cat_title.set_halign(gtk::Align::Start);
            cat_title.set_hexpand(true);

            let category_summary_label = gtk::Label::new(None);
            category_summary_label.add_css_class("caption");
            category_summary_label.add_css_class("dim-label");
            category_summary_label.set_halign(gtk::Align::End);

            header_hbox.append(&cat_title);
            header_hbox.append(&category_summary_label);

            let category_drawing_area = gtk::DrawingArea::new();
            category_drawing_area.set_content_height(20);
            category_drawing_area.set_hexpand(true);

            let category_segments = Rc::new(RefCell::new(Vec::new()));
            let category_total = Rc::new(Cell::new(0u64));
            setup_segmented_bar_drawing(
                &category_drawing_area,
                category_segments.clone(),
                category_total.clone(),
            );

            let category_legend = gtk::FlowBox::new();
            category_legend.set_selection_mode(gtk::SelectionMode::None);
            category_legend.set_column_spacing(12);
            category_legend.set_row_spacing(4);
            category_legend.set_max_children_per_line(6);

            cat_vbox.append(&header_hbox);
            cat_vbox.append(&category_drawing_area);
            cat_vbox.append(&category_legend);
            cat_row.set_child(Some(&cat_vbox));
            group.add(&cat_row);

            imp.devices_box.append(&group);

            widgets_vec.push(DeviceAnalysisWidgets {
                gpu_index: i,
                gpu_identifier: identifier,
                short_device_tag,
                full_device_title,
                is_apu,
                group,
                vram_graph,
                gtt_graph,
                category_summary_label,
                category_drawing_area,
                category_segments,
                category_total,
                category_legend,
            });
        }

        if gpus.len() > 1 {
            self.set_property("tab_detail_string", format!("{} GPUs", gpus.len()));
        } else if let Some(first) = gpus.first()
            && let Ok(name) = first.name()
        {
            self.set_property("tab_detail_string", name);
        }

        imp.device_widgets.replace(widgets_vec);
    }

    pub fn refresh_page(
        &self,
        gpus_data: &[GpuData],
        apps: &AppsContext,
        llama_probe: &LlamaProbeSnapshot,
    ) {
        let imp = self.imp();
        let dev_widgets = imp.device_widgets.borrow();

        let mut device_tag_by_id: HashMap<GpuIdentifier, (usize, String, bool)> = HashMap::new();
        for dw in dev_widgets.iter() {
            device_tag_by_id.insert(
                dw.gpu_identifier,
                (dw.gpu_index, dw.short_device_tag.clone(), dw.is_apu),
            );
        }

        let mut overall_used_bytes = 0u64;
        let mut overall_total_bytes = 0u64;

        // 1. Update Per-GPU Graphs & Category Stacked Bars
        for dw in dev_widgets.iter() {
            let Some(gpu_data) = gpus_data
                .iter()
                .find(|d| d.gpu_identifier == dw.gpu_identifier)
            else {
                continue;
            };

            let used_vram = gpu_data
                .used_vram
                .unwrap_or_else(|| apps.dedicated_vram_usage(dw.gpu_identifier));
            let total_vram = gpu_data.total_vram.unwrap_or(0);

            dw.vram_graph
                .add_storage_point(Some(used_vram), gpu_data.total_vram);

            let used_gtt = gpu_data
                .used_gtt_mem
                .unwrap_or_else(|| apps.gtt_usage(dw.gpu_identifier));
            let total_gtt = gpu_data.total_gtt_mem.unwrap_or(0);

            if total_gtt > 0 {
                dw.gtt_graph.set_visible(true);
                dw.gtt_graph
                    .add_storage_point(Some(used_gtt), Some(total_gtt));
            } else {
                dw.gtt_graph.set_visible(false);
            }

            // Primary pool for the category bar:
            // On discrete GPUs, we chart Dedicated VRAM (and note GTT spill if > 0).
            // On APUs where GTT is the main unified pool (e.g. 2 GiB carveout + 60 GiB GTT), we chart combined VRAM + GTT used against effective pool.
            let (pool_used, pool_total) = if dw.is_apu && total_gtt > 0 {
                let comb_used = used_vram.saturating_add(used_gtt);
                let comb_total = total_vram.saturating_add(total_gtt);
                (comb_used, comb_total)
            } else {
                (used_vram, total_vram)
            };

            overall_used_bytes = overall_used_bytes.saturating_add(used_vram);
            overall_total_bytes = overall_total_bytes.saturating_add(total_vram);

            let mut cat_totals: HashMap<String, u64> = HashMap::new();
            let mut attributed_sum = 0u64;

            for proc in apps.processes_iter() {
                if let Some(stats) = proc.data.gpu_usage_stats.get(&dw.gpu_identifier) {
                    let proc_bytes = if dw.is_apu && total_gtt > 0 {
                        stats.mem_bytes().unwrap_or(0)
                    } else {
                        stats.vram_bytes()
                    };
                    if proc_bytes == 0 {
                        continue;
                    }
                    let cat = proc
                        .data
                        .ai_info
                        .as_ref()
                        .map(|ai| ai.category.as_str())
                        .unwrap_or("System/App");
                    *cat_totals.entry(cat.to_string()).or_insert(0) += proc_bytes;
                    attributed_sum = attributed_sum.saturating_add(proc_bytes);
                }
            }

            let order = [
                "LLM",
                "AI",
                "Compute",
                "3D/Game",
                "Video",
                "Compositor",
                "Browser",
                "System/App",
            ];
            let mut segments = Vec::new();
            for &cat_name in &order {
                if let Some(&b) = cat_totals.get(cat_name)
                    && b > 0
                {
                    segments.push(BarSegment {
                        label: cat_name.to_string(),
                        bytes: b,
                        color: category_color(cat_name),
                    });
                }
            }

            let unattributed = pool_used.saturating_sub(attributed_sum);
            if unattributed > 0 {
                segments.push(BarSegment {
                    label: "Kernel / Unattributed".to_string(),
                    bytes: unattributed,
                    color: category_color("Unattributed"),
                });
            }

            let effective_cap = pool_total.max(pool_used).max(attributed_sum).max(1);
            let free_bytes = effective_cap.saturating_sub(pool_used.max(attributed_sum));

            let spill_note = if !dw.is_apu && used_gtt > 0 {
                format!(" · GTT Spill: {}", convert_storage(used_gtt as f64, false))
            } else if dw.is_apu {
                format!(
                    "VRAM: {} / {} · GTT Unified: {} / {}",
                    convert_storage(used_vram as f64, false),
                    convert_storage(total_vram as f64, false),
                    convert_storage(used_gtt as f64, false),
                    convert_storage(total_gtt as f64, false)
                )
            } else {
                format!(
                    "VRAM: {} / {}",
                    convert_storage(used_vram as f64, false),
                    convert_storage(total_vram as f64, false)
                )
            };
            dw.category_summary_label.set_label(&spill_note);

            *dw.category_segments.borrow_mut() = segments.clone();
            dw.category_total.set(effective_cap);
            dw.category_drawing_area.queue_draw();
            populate_legend_flowbox(&dw.category_legend, &segments, Some(free_bytes));
        }

        // Update sidebar meter for VRAM Analysis tab
        let vram_frac = if overall_total_bytes > 0 {
            (overall_used_bytes as f64 / overall_total_bytes as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.set_property("usage", vram_frac);
        let mut usage_labels = UsageLabels::default();
        usage_labels.add_with_icon(
            "memory-symbolic",
            i18n("Total Dedicated VRAM Usage"),
            format!(
                "{} / {}",
                convert_storage(overall_used_bytes as f64, false),
                convert_storage(overall_total_bytes as f64, false)
            ),
        );
        self.set_tab_usage_labels(usage_labels);

        // 2. Rebuild AI & LLM Workload Inspector Cards
        self.refresh_llm_inspector(apps, llama_probe, &device_tag_by_id, &dev_widgets);

        // 3. Rebuild Per-Process GPU & VRAM Attribution List
        self.refresh_processes_table(apps, llama_probe, &device_tag_by_id);
    }

    fn refresh_llm_inspector(
        &self,
        apps: &AppsContext,
        llama_probe: &LlamaProbeSnapshot,
        device_tag_by_id: &HashMap<GpuIdentifier, (usize, String, bool)>,
        dev_widgets: &[DeviceAnalysisWidgets],
    ) {
        let imp = self.imp();
        while let Some(child) = imp.llm_inspector_box.first_child() {
            imp.llm_inspector_box.remove(&child);
        }

        let mut card_count = 0;

        // First: Show probed llama-server Router / Server Summary rows
        for server in &llama_probe.servers {
            let target_device_label = if server.target_v100_cuda {
                dev_widgets
                    .iter()
                    .find(|d| !d.is_apu)
                    .map(|d| d.short_device_tag.clone())
                    .unwrap_or_else(|| "GPU 1 (CUDA / Discrete)".to_string())
            } else {
                dev_widgets
                    .iter()
                    .find(|d| d.is_apu)
                    .or_else(|| dev_widgets.last())
                    .map(|d| d.short_device_tag.clone())
                    .unwrap_or_else(|| "GPU (ROCm / APU)".to_string())
            };

            let loaded_names: Vec<String> = server
                .models
                .iter()
                .filter(|m| m.status == "loaded")
                .map(|m| m.model_id.clone())
                .collect();
            let loaded_summary = if loaded_names.is_empty() {
                "No models currently loaded in VRAM (on-demand autoload ready)".to_string()
            } else {
                format!("Loaded models: {}", loaded_names.join(", "))
            };

            let row = adw::ActionRow::new();
            row.add_css_class("card");
            let mode_str = if server.is_router {
                "Router Mode"
            } else {
                "Worker Mode"
            };
            row.set_title(&glib::markup_escape_text(&format!(
                "[{}] llama-server :{} ({} · {}/{} loaded)",
                target_device_label,
                server.port,
                mode_str,
                server.loaded_count,
                server.total_presets
            )));
            row.set_subtitle(&glib::markup_escape_text(&format!(
                "Build: {} · Autoload: {} · {}",
                if server.build_info.is_empty() {
                    "llama.cpp"
                } else {
                    &server.build_info
                },
                if server.models_autoload { "Yes" } else { "No" },
                loaded_summary
            )));
            row.set_subtitle_selectable(true);
            imp.llm_inspector_box.append(&row);
            card_count += 1;
        }

        // Second: Show rich per-model / per-process AI & LLM Inspector Cards
        let mut ai_procs: Vec<_> = apps
            .processes_iter()
            .filter(|p| {
                if let Some(ref ai) = p.data.ai_info {
                    !ai.is_router
                        && (ai.category == "LLM"
                            || ai.category == "AI"
                            || ai.primary_gguf.is_some())
                } else {
                    false
                }
            })
            .collect();

        ai_procs.sort_by(|a, b| {
            b.gpu_mem_usage()
                .cmp(&a.gpu_mem_usage())
                .then_with(|| b.mem_usage().cmp(&a.mem_usage()))
        });

        for proc in ai_procs {
            let Some(ref ai) = proc.data.ai_info else {
                continue;
            };

            let device_badge = proc
                .data
                .gpu_usage_stats
                .keys()
                .filter_map(|id| device_tag_by_id.get(id).map(|(_, tag, _)| tag.clone()))
                .next()
                .unwrap_or_else(|| {
                    if ai.n_gpu_layers == Some(0) {
                        "CPU Only (--n-gpu-layers 0)".to_string()
                    } else {
                        "System Memory / Host".to_string()
                    }
                });

            let live_telemetry: Option<&LlamaModelTelemetry> = ai
                .server_port
                .and_then(|port| llama_probe.by_worker_port.get(&port))
                .or_else(|| {
                    ai.model_name
                        .as_ref()
                        .and_then(|name| llama_probe.by_model_alias.get(&name.to_ascii_lowercase()))
                });

            let card_row = adw::PreferencesRow::new();
            card_row.add_css_class("card");
            card_row.set_activatable(false);

            let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
            vbox.set_margin_top(12);
            vbox.set_margin_bottom(12);
            vbox.set_margin_start(14);
            vbox.set_margin_end(14);

            let title_text = format!(
                "[{}] {} — {} (PID {})",
                device_badge,
                ai.model_name.as_deref().unwrap_or(&proc.display_name),
                ai.kind_label,
                proc.data.pid
            );
            let title_lbl = gtk::Label::new(Some(&title_text));
            title_lbl.add_css_class("heading");
            title_lbl.set_halign(gtk::Align::Start);
            title_lbl.set_wrap(true);
            title_lbl.set_selectable(true);
            vbox.append(&title_lbl);

            let total_gpu = proc.gpu_mem_usage();
            let vram_only: u64 = proc
                .data
                .gpu_usage_stats
                .values()
                .map(GpuUsageStats::vram_bytes)
                .sum();
            let gtt_only: u64 = proc
                .data
                .gpu_usage_stats
                .values()
                .map(GpuUsageStats::gtt_bytes)
                .sum();

            let mem_summary = format!(
                "Runtime: {} · Total GPU Memory: {} (Dedicated VRAM: {} · GTT/Unified: {}) · Host RSS: {}",
                ai.runtime_label,
                convert_storage(total_gpu as f64, false),
                convert_storage(vram_only as f64, false),
                convert_storage(gtt_only as f64, false),
                convert_storage(proc.mem_usage() as f64, false)
            );
            let sub_lbl = gtk::Label::new(Some(&mem_summary));
            sub_lbl.add_css_class("caption");
            sub_lbl.set_halign(gtk::Align::Start);
            sub_lbl.set_wrap(true);
            vbox.append(&sub_lbl);

            if let Some(ref gguf) = ai.primary_gguf {
                let kv_tok_str = gguf
                    .kv_bytes_per_token_f16
                    .map(|b| format!("{}/token (f16)", convert_storage(b as f64, false)))
                    .unwrap_or_else(|| "N/A".to_string());
                let gguf_line = format!(
                    "GGUF Header: arch={} · params={} · quant={} · layers={} · ctx={} · KV cost={}",
                    gguf.arch,
                    gguf.params_label,
                    gguf.quant,
                    gguf.n_layers,
                    ai.ctx_tokens
                        .or(gguf.ctx_train)
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "?".to_string()),
                    kv_tok_str
                );
                let gguf_lbl = gtk::Label::new(Some(&gguf_line));
                gguf_lbl.add_css_class("caption");
                gguf_lbl.add_css_class("dim-label");
                gguf_lbl.set_halign(gtk::Align::Start);
                gguf_lbl.set_wrap(true);
                vbox.append(&gguf_lbl);
            }

            if let Some(live) = live_telemetry {
                let slots_str = if let Some(ref s) = live.slots {
                    format!(
                        "{}/{} slots busy · n_ctx={} · last prompt={} tok · decoded={} tok",
                        s.busy_slots,
                        s.total_slots,
                        s.n_ctx,
                        s.last_prompt_tokens,
                        s.last_decoded_tokens
                    )
                } else {
                    "idle".to_string()
                };
                let mods_str = if live.modalities.is_empty() {
                    "text".to_string()
                } else {
                    format!("text, {}", live.modalities.join(", "))
                };
                let live_line = format!(
                    "llama-server Live Probe (:{}{}): status={} · {} · modalities=[{}]{}",
                    live.router_port,
                    live.worker_port
                        .map(|wp| format!(" → worker :{wp}"))
                        .unwrap_or_default(),
                    live.status,
                    slots_str,
                    mods_str,
                    if live.is_sleeping { " · SLEEPING" } else { "" }
                );
                let live_lbl = gtk::Label::new(Some(&live_line));
                live_lbl.add_css_class("caption");
                live_lbl.set_halign(gtk::Align::Start);
                live_lbl.set_wrap(true);
                vbox.append(&live_lbl);
            }

            // Segmented bar for Weights | Vision (mmproj) | KV Cache | Compute | Runtime Overhead
            let bar_total = total_gpu
                .max(
                    ai.weights_vram_bytes
                        .saturating_add(ai.mmproj_vram_bytes)
                        .saturating_add(ai.kv_cache_vram_bytes)
                        .saturating_add(ai.compute_vram_bytes)
                        .saturating_add(ai.runtime_overhead_bytes),
                );
            if bar_total > 0 {
                let segs = vec![
                    BarSegment {
                        label: "Model Weights".to_string(),
                        bytes: ai.weights_vram_bytes,
                        color: (0.75, 0.38, 0.80),
                    },
                    BarSegment {
                        label: "Vision Projector (mmproj)".to_string(),
                        bytes: ai.mmproj_vram_bytes,
                        color: (0.21, 0.52, 0.89),
                    },
                    BarSegment {
                        label: format!("KV Cache ({}/{})", ai.kv_type_k, ai.kv_type_v),
                        bytes: ai.kv_cache_vram_bytes,
                        color: (1.00, 0.47, 0.00),
                    },
                    BarSegment {
                        label: "Compute Buffers".to_string(),
                        bytes: ai.compute_vram_bytes,
                        color: (0.96, 0.76, 0.07),
                    },
                    BarSegment {
                        label: "Runtime / Context Overhead".to_string(),
                        bytes: ai.runtime_overhead_bytes,
                        color: (0.47, 0.46, 0.48),
                    },
                ];

                let da = gtk::DrawingArea::new();
                da.set_content_height(14);
                da.set_hexpand(true);
                setup_segmented_bar_drawing(
                    &da,
                    Rc::new(RefCell::new(segs.clone())),
                    Rc::new(Cell::new(bar_total)),
                );

                let legend = gtk::FlowBox::new();
                legend.set_selection_mode(gtk::SelectionMode::None);
                legend.set_column_spacing(12);
                legend.set_row_spacing(4);
                legend.set_max_children_per_line(5);
                populate_legend_flowbox(&legend, &segs, None);

                vbox.append(&da);
                vbox.append(&legend);
            }

            card_row.set_child(Some(&vbox));
            imp.llm_inspector_box.append(&card_row);
            card_count += 1;
        }

        imp.llm_inspector_group.set_visible(card_count > 0);
    }

    fn refresh_processes_table(
        &self,
        apps: &AppsContext,
        llama_probe: &LlamaProbeSnapshot,
        device_tag_by_id: &HashMap<GpuIdentifier, (usize, String, bool)>,
    ) {
        let imp = self.imp();
        while let Some(child) = imp.processes_list.first_child() {
            imp.processes_list.remove(&child);
        }

        // Collect all (Process, GpuIdentifier, GpuUsageStats) entries so multi-GPU processes clearly show per-device rows
        let mut rows_data = Vec::new();

        for proc in apps.processes_iter() {
            if proc.executable_name.starts_with("resources") {
                continue;
            }
            for (&gpu_id, stats) in &proc.data.gpu_usage_stats {
                let vram = stats.vram_bytes();
                let gtt = stats.gtt_bytes();
                let total = stats.mem_bytes().unwrap_or(0);
                let gpu_frac = proc
                    .gpu_usage_stats_last
                    .get(&gpu_id)
                    .and_then(|old| {
                        let dt = proc.data.timestamp.saturating_sub(proc.timestamp_last);
                        stats.gfx_fraction(old, dt)
                    })
                    .unwrap_or(0.0);

                if total == 0 && gpu_frac < 0.001 && proc.data.ai_info.is_none() {
                    continue;
                }

                rows_data.push((proc, gpu_id, vram, gtt, total, gpu_frac));
            }
        }

        rows_data.sort_by(|a, b| {
            b.4.cmp(&a.4)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.0.data.pid.cmp(&b.0.data.pid))
        });

        for (proc, gpu_id, vram, gtt, total, gpu_frac) in rows_data {
            let (_, dev_tag, is_apu) = device_tag_by_id
                .get(&gpu_id)
                .cloned()
                .unwrap_or((0, format!("GPU ({gpu_id})"), false));

            let ai = proc.data.ai_info.as_ref();
            let kind_rt = ai
                .map(|a| format!("{} · {}", a.kind_label, a.runtime_label))
                .unwrap_or_else(|| "graphics/UI · DRM".to_string());

            let mut inside = ai
                .map(|a| a.whats_inside.clone())
                .unwrap_or_else(|| "GPU surfaces & buffers".to_string());

            if let Some(a) = ai
                && let Some(port) = a.server_port
                && let Some(live) = llama_probe.by_worker_port.get(&port)
                && let Some(ref s) = live.slots
            {
                inside.push_str(&format!(" · slots {}/{} busy", s.busy_slots, s.total_slots));
            }

            let row = adw::ActionRow::new();
            row.set_title(&glib::markup_escape_text(&format!(
                "[{}] {} (PID {}) — {}",
                dev_tag, proc.display_name, proc.data.pid, kind_rt
            )));

            let gtt_label = if is_apu { "GTT Unified" } else { "GTT Spill" };
            let subtitle = format!(
                "Total GPU: {} (VRAM: {} · {}: {}) · GPU Usage: {} · Inside: {}",
                convert_storage(total as f64, false),
                convert_storage(vram as f64, false),
                gtt_label,
                convert_storage(gtt as f64, false),
                convert_fraction(f64::from(gpu_frac), true),
                inside
            );
            row.set_subtitle(&glib::markup_escape_text(&subtitle));
            row.set_subtitle_selectable(true);

            let icon_img = gtk::Image::from_gicon(&proc.icon);
            icon_img.set_pixel_size(24);
            row.add_prefix(&icon_img);

            let mem_badge = gtk::Label::new(Some(&convert_storage(total as f64, false)));
            mem_badge.add_css_class("heading");
            mem_badge.set_valign(gtk::Align::Center);
            row.add_suffix(&mem_badge);

            imp.processes_list.append(&row);
        }
    }
}
