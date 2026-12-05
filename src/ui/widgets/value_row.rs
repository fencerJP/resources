use std::fmt::Write as _;

use adw::{prelude::*, subclass::prelude::*};
use gtk::glib;

use crate::utils::{
    i18n::i18n,
    units::{
        convert_fraction, convert_frequency, convert_power, convert_speed,
        convert_speed_bits_decimal, convert_storage, format_time, format_time_integer,
    },
};

fn set_optional_subtitle<S: AsRef<str>>(row: &impl IsA<adw::ActionRow>, value: Option<S>) {
    match value {
        Some(value) => row.set_subtitle(value.as_ref()),
        None => row.set_subtitle(&i18n("N/A")),
    }
}

mod imp {
    use super::*;

    macro_rules! value_row_imp {
        ($imp_name:ident, $row_name:ident) => {
            #[derive(Default)]
            pub struct $imp_name;

            #[glib::object_subclass]
            impl ObjectSubclass for $imp_name {
                const NAME: &'static str = stringify!($row_name);
                type Type = super::$row_name;
                type ParentType = adw::ActionRow;
            }

            impl ObjectImpl for $imp_name {
                fn constructed(&self) {
                    self.parent_constructed();
                    self.obj().set_use_markup(false);
                }
            }

            impl WidgetImpl for $imp_name {}
            impl ListBoxRowImpl for $imp_name {}
            impl PreferencesRowImpl for $imp_name {}
            impl ActionRowImpl for $imp_name {}
        };
    }

    value_row_imp!(PercentageRow, ResPercentageRow);
    value_row_imp!(StorageRow, ResStorageRow);
    value_row_imp!(SpeedRow, ResSpeedRow);
    value_row_imp!(FrequencyRow, ResFrequencyRow);
    value_row_imp!(PowerRow, ResPowerRow);
    value_row_imp!(IntegerRow, ResIntegerRow);
    value_row_imp!(TextRow, ResTextRow);
    value_row_imp!(TimeRow, ResTimeRow);
}

macro_rules! value_row {
    ($row_name:ident, $imp_name:ident) => {
        glib::wrapper! {
            pub struct $row_name(ObjectSubclass<imp::$imp_name>)
                @extends adw::ActionRow, adw::PreferencesRow, gtk::ListBoxRow, gtk::Widget,
                @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Actionable;
        }
    };
}

value_row!(ResPercentageRow, PercentageRow);
value_row!(ResStorageRow, StorageRow);
value_row!(ResSpeedRow, SpeedRow);
value_row!(ResFrequencyRow, FrequencyRow);
value_row!(ResPowerRow, PowerRow);
value_row!(ResIntegerRow, IntegerRow);
value_row!(ResTextRow, TextRow);
value_row!(ResTimeRow, TimeRow);

impl ResPercentageRow {
    pub fn set_fraction(&self, fraction: Option<f64>) {
        set_optional_subtitle(
            self,
            fraction.map(|fraction| convert_fraction(fraction, true)),
        );
    }

    pub fn set_fraction_precise(&self, fraction: Option<f64>) {
        set_optional_subtitle(
            self,
            fraction.map(|fraction| convert_fraction(fraction, false)),
        );
    }
}

impl ResStorageRow {
    pub fn set_bytes(&self, bytes: Option<f64>) {
        set_optional_subtitle(self, bytes.map(|bytes| convert_storage(bytes, false)));
    }
}

impl ResSpeedRow {
    pub fn set_bytes_per_second(&self, bytes_per_second: Option<f64>) {
        set_optional_subtitle(
            self,
            bytes_per_second.map(|speed| convert_speed(speed, false)),
        );
    }

    pub fn set_bits_per_second(&self, bits_per_second: Option<f64>) {
        set_optional_subtitle(self, bits_per_second.map(convert_speed_bits_decimal));
    }

    pub fn set_display_text<S: AsRef<str>>(&self, text: Option<S>) {
        set_optional_subtitle(self, text);
    }
}

impl ResFrequencyRow {
    pub fn set_hertz(&self, hertz: Option<f64>) {
        set_optional_subtitle(self, hertz.map(convert_frequency));
    }
}

impl ResPowerRow {
    pub fn set_watts(&self, watts: Option<f64>) {
        set_optional_subtitle(self, watts.map(convert_power));
    }

    pub fn set_watts_with_cap(&self, watts: Option<f64>, cap: Option<f64>) {
        let mut subtitle = watts.map_or_else(|| i18n("N/A"), convert_power);
        if let Some(cap) = cap {
            let _ = write!(subtitle, " / {}", convert_power(cap));
        }
        self.set_subtitle(&subtitle);
    }
}

impl ResIntegerRow {
    pub fn set_integer<T: ToString>(&self, value: Option<T>) {
        set_optional_subtitle(self, value.map(|value| value.to_string()));
    }
}

impl ResTextRow {
    pub fn set_text<S: AsRef<str>>(&self, text: Option<S>) {
        set_optional_subtitle(self, text);
    }
}

impl ResTimeRow {
    pub fn set_seconds(&self, seconds: Option<f64>) {
        set_optional_subtitle(self, seconds.map(format_time));
    }

    pub fn set_seconds_integer(&self, seconds: Option<isize>) {
        set_optional_subtitle(self, seconds.map(format_time_integer));
    }
}
