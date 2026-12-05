use adw::{ActionRow, prelude::ActionRowExt};
use gtk::{IconLookupFlags, IconTheme, TextDirection, gdk, gio, prelude::*};

use crate::{
    ui::widgets::stack_sidebar_item::UsageLabels,
    utils::{
        i18n::i18n,
        units::{convert_fraction, convert_storage, convert_temperature},
    },
};

extern crate pastey;

#[macro_export]
macro_rules! gstring_getter_setter {
    ($($gstring_name:ident),*) => {
        $(
            pub fn $gstring_name(&self) -> glib::GString {
                let $gstring_name = self.$gstring_name.take();
                self.$gstring_name.set($gstring_name.clone());
                $gstring_name
            }

            pastey::paste! {
                pub fn [<set_ $gstring_name>](&self, $gstring_name: &str) {
                    self.$gstring_name.set(glib::GString::from($gstring_name));
                }
            }
        )*
    };
}

#[macro_export]
macro_rules! gstring_option_getter_setter {
    ($($gstring_name:ident),*) => {
        $(
            pub fn $gstring_name(&self) -> Option<glib::GString> {
                let $gstring_name = self.$gstring_name.take();
                self.$gstring_name.set($gstring_name.clone());
                $gstring_name
            }

            pastey::paste! {
                pub fn [<set_ $gstring_name>](&self, $gstring_name: Option<&str>) {
                    self.$gstring_name.set($gstring_name.map(glib::GString::from));
                }
            }
        )*
    };
}

fn set_subtitle_maybe<S: AsRef<str>>(subtitle: Option<S>, action_row: &ActionRow) {
    if let Some(subtitle) = subtitle {
        action_row.set_subtitle(subtitle.as_ref());
    } else {
        action_row.set_subtitle(&i18n("N/A"));
    }
}

fn set_subtitle_converted_maybe<T, S: AsRef<str>, F: Fn(T) -> S>(
    value: Option<T>,
    stringify_fn: F,
    action_row: &ActionRow,
) {
    set_subtitle_maybe(value.map(stringify_fn), action_row);
}

fn set_subtitle_boolean(boolean: bool, action_row: &ActionRow) -> String {
    let subtitle = if boolean { i18n("Yes") } else { i18n("No") };

    action_row.set_subtitle(&subtitle);

    subtitle
}

fn set_subtitle_boolean_maybe(boolean: Option<bool>, action_row: &ActionRow) -> String {
    if let Some(boolean) = boolean {
        set_subtitle_boolean(boolean, action_row)
    } else {
        action_row.set_subtitle(&i18n("N/A"));
        i18n("N/A")
    }
}

fn gpu_npu_usage_string(
    usage_fraction: Option<f64>,
    used_memory: Option<u64>,
    total_memory: Option<u64>,
    temperature: Option<f64>,
) -> UsageLabels {
    let mut labels = UsageLabels::default();

    if let Some(usage_fraction) = usage_fraction {
        labels.add_with_icon(
            "speedometer-symbolic",
            i18n("Usage"),
            convert_fraction(usage_fraction, true),
        );
    }

    if let (Some(used_memory), Some(total_memory)) = (used_memory, total_memory) {
        labels.add_with_icon(
            "memory-symbolic",
            i18n("Memory Usage"),
            convert_fraction(used_memory as f64 / total_memory as f64, true),
        );
    } else if let Some(used_memory) = used_memory {
        labels.add_with_icon(
            "memory-symbolic",
            i18n("Memory Usage"),
            convert_storage(used_memory as f64, true),
        );
    }

    if let Some(temperature) = temperature {
        labels.add_with_icon(
            "thermometer-symbolic",
            i18n("Temperature"),
            convert_temperature(temperature),
        );
    }

    labels
}

pub fn icon_is_symbolic(icon: &gio::Icon) -> bool {
    const SYMBOLIC_SUFFIXES: [&str; 4] = [
        "-symbolic.svg",
        "-symbolic-ltr.svg",
        "-symbolic-rtl.svg",
        ".symbolic.png",
    ];

    let display = gtk::is_initialized_main_thread()
        .then(gdk::Display::default)
        .flatten();

    let Some(display) = display else {
        return icon
            .downcast_ref::<gio::ThemedIcon>()
            .is_some_and(|themed| {
                themed
                    .names()
                    .iter()
                    .any(|name| name.ends_with("-symbolic"))
            });
    };

    // IconPaintable::is_symbolic() is deprecated unfortunately
    IconTheme::for_display(&display)
        .lookup_by_gicon(icon, 16, 1, TextDirection::None, IconLookupFlags::empty())
        .file()
        .and_then(|file| file.basename())
        .is_some_and(|filename| {
            let filename = filename.to_string_lossy();
            SYMBOLIC_SUFFIXES
                .iter()
                .any(|suffix| filename.ends_with(suffix))
        })
}

pub mod dialogs;
pub mod pages;
pub mod widgets;
pub mod window;
