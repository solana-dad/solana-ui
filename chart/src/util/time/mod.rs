//! Port of raze-charts `src/util/time/index.ts`: the module tree, and its re-exports.
//!
//! Shared time core (AD-06): one implementation of zone offsets, calendar
//! arithmetic and weighted ticks for the financial widget and native /chart.
//! Formatting lives in [`crate::util::intl`].

pub mod calendar_ticks;
pub mod zone;

pub use zone::{
    civil_from_days, days_from_civil, fields_from_wall, get_time_zone, is_valid_time_zone, local_time_zone_id, resolve_time_zone_id, utc_zone,
    wall_from_fields, DAY_MS, HOUR_MS, MAX_DATE_MS, MINUTE_MS, SECOND_MS, UTC_ZONE_ID,
};
pub use zone::{CivilDate, Disambiguation, TimeZone, WallParts};

pub use calendar_ticks::{
    add_calendar, add_wall, aligned_weight, bar_ticks, boundary_weight, calendar_ticks, compute_tick_weights, floor_to_calendar, floor_wall,
    tick_labeler, tick_level, tick_weight, TickWeight, DEFAULT_TICK_SPACING, DEFAULT_WEEK_START, NO_TICK, TICK_LEVELS,
};
pub use calendar_ticks::{
    BarTickOptions, CalendarTick, CalendarTickOptions, TickFormatInput, TickLabelOptions, TickLabeler, TickLevel, TickSelectionOptions,
    TickUnit, TickWeightOptions, TimedPoint, WeekStart,
};
