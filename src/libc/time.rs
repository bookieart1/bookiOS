/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `time.h` (C) and `sys/time.h` (POSIX)

use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::libc::clocale::{setlocale, LC_CTYPE};
use crate::libc::errno::set_errno;
use crate::libc::stdio::printf::{isspace, isspace_inner};
use crate::mem::{guest_size_of, ConstPtr, GuestUSize, MutPtr, Ptr, SafeRead};
use crate::Environment;
use std::ops::Range;
use std::time::{Duration, Instant, SystemTime};

#[derive(Default)]
pub struct State {
    /// Temporary static storage for the return value of `gmtime` or
    /// `localtime`. The standard allows calls to either to overwrite it.
    gmtime_tmp: Option<MutPtr<tm>>,
    /// Static 26-byte C string returned by `ctime`. Each call overwrites it.
    ctime_tmp: Option<MutPtr<u8>>,
}

// time.h (C)

#[allow(non_camel_case_types)]
/// Time in seconds since UNIX epoch (1970-01-01 00:00:00)
pub type time_t = i32;

/// Darwin's legacy process timezone globals. touchHLE currently models local
/// time as UTC, so the seconds-west offset and daylight-saving flag are both
/// zero. These are data symbols (not pointer constants): guest code loads the
/// values directly from the addresses installed by dyld.
pub const CONSTANTS: ConstantExports = &[
    (
        "_timezone",
        HostConstant::Custom(|env| env.mem.alloc_and_write(0i32).cast_void().cast_const()),
    ),
    (
        "_daylight",
        HostConstant::Custom(|env| env.mem.alloc_and_write(0i32).cast_void().cast_const()),
    ),
];

#[allow(non_camel_case_types)]
type clock_t = u64;

const CLOCKS_PER_SEC: clock_t = 1000000;

fn clock(env: &mut Environment) -> clock_t {
    Instant::now()
        .duration_since(env.startup_time)
        .as_secs()
        .wrapping_mul(CLOCKS_PER_SEC)
}

#[allow(non_camel_case_types)]
type posix_clock_t = u32;

#[repr(C, packed)]
#[derive(Copy, Clone)]
struct tms {
    tms_utime: posix_clock_t,
    tms_stime: posix_clock_t,
    tms_cutime: posix_clock_t,
    tms_cstime: posix_clock_t,
}
unsafe impl SafeRead for tms {}

const POSIX_CLOCK_TICKS_PER_SECOND: u64 = 100;

fn times(env: &mut Environment, out: MutPtr<tms>) -> posix_clock_t {
    // touchHLE does not yet distinguish guest user and system CPU time. A
    // monotonic process-clock approximation preserves the API's timing and
    // ordering guarantees without exposing host-specific process accounting.
    let elapsed = Instant::now().duration_since(env.startup_time);
    let ticks = elapsed
        .as_secs()
        .saturating_mul(POSIX_CLOCK_TICKS_PER_SECOND)
        .saturating_add(
            u64::from(elapsed.subsec_nanos()) * POSIX_CLOCK_TICKS_PER_SECOND / 1_000_000_000,
        );
    let ticks = ticks.min(u64::from(posix_clock_t::MAX)) as posix_clock_t;

    if !out.is_null() {
        env.mem.write(
            out,
            tms {
                tms_utime: ticks,
                tms_stime: 0,
                tms_cutime: 0,
                tms_cstime: 0,
            },
        );
    }
    ticks
}

fn time(env: &mut Environment, out: MutPtr<time_t>) -> time_t {
    // TODO: handle errno properly
    set_errno(env, 0);

    let time64 = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let time = time64 as time_t;
    if time64 != time as u64 {
        log_once!("Warning: [time] system clock is beyond Y2K38 and might confuse the app");
    }
    if !out.is_null() {
        env.mem.write(out, time);
    }
    time
}

fn difftime(_env: &mut Environment, time1: time_t, time0: time_t) -> f64 {
    f64::from(time1) - f64::from(time0)
}

fn tzset(_env: &mut Environment) {
    log!("TODO: tzset()");
}

#[allow(non_camel_case_types)]
#[repr(C, packed)]
#[derive(Copy, Clone, Debug)]
/// `struct tm`, fields count from 0 unless marked otherwise
pub struct tm {
    /// second of the minute
    pub tm_sec: i32,
    /// minute of the hour
    pub tm_min: i32,
    /// hour of the day (24-hour)
    pub tm_hour: i32,
    /// day of the month (**from 1**)
    pub tm_mday: i32,
    /// month of the year
    pub tm_mon: i32,
    /// year with 1900 subtracted from it
    pub tm_year: i32,
    /// day of the week (where Sunday is the first day)
    tm_wday: i32,
    /// day of the year
    tm_yday: i32,
    /// 1 if daylight saving time is in effect
    tm_isdst: i32,
    /// timezone offset from UTC in seconds
    tm_gmtoff: i32,
    /// abbreviated timezone name (not `const` in C but why not?)
    tm_zone: ConstPtr<u8>,
}
unsafe impl SafeRead for tm {}

impl tm {
    /// A helper function to create a `struct tm` from components.
    /// Right now is used to convert from `DateTime` of `zip` crate.
    ///
    /// Note: Months input is counted from 1.
    pub fn from(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Self {
        tm {
            tm_year: (year - 1900).into(),
            tm_mon: (month - 1).into(),
            tm_mday: day.into(),
            tm_hour: hour.into(),
            tm_min: minute.into(),
            tm_sec: second.into(),
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: Ptr::null(),
        }
    }
}

// Helpers for timestamp to calendar date conversion, all of these are our own
// original implementation details.
const fn is_leap_year(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}
/// Number of years in a Gregorian calendar cycle (leap year function cycle)
const CYCLE_YEARS: i32 = 400;
/// Lookup table where the index is the number of years since the first year in
/// a Gregorian calendar cycle (400 years), and the value is the number of days
/// between the first day in that year and the first day in the first year.
/// Intended for binary search.
const YEAR_TO_DAY: [i32; CYCLE_YEARS as usize] = calc_year_to_day().0;
/// Number of days in a Gregorian calendar cycle
const CYCLE_DAYS: i32 = calc_year_to_day().1;
const fn calc_year_to_day() -> ([i32; CYCLE_YEARS as usize], i32) {
    let mut table = [0i32; CYCLE_YEARS as usize];
    let mut day = 0;
    let mut year = 0;
    while year < CYCLE_YEARS {
        table[year as usize] = day;
        day += if is_leap_year(year) { 366 } else { 365 };
        year += 1;
    }
    (table, day)
}
/// Lookup table where the index is the number of months since the first month
/// of the year, and the value is the number of days in that month in a non-leap
/// year.
const DAYS_IN_MONTH: [i32; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
/// Lookup table where the index is the number of months since the first month
/// in a non-leap year, and the value is the number of days between that month's
/// first day and the first day of the year. Intended for binary search.
const MONTH_TO_DAY_NONLEAP: [i32; 12] = calc_month_to_day(false);
/// [MONTH_TO_DAY_NONLEAP] but for leap years.
const MONTH_TO_DAY_LEAP: [i32; 12] = calc_month_to_day(true);
const fn calc_month_to_day(leap_year: bool) -> [i32; 12] {
    let mut table = [0i32; 12];
    let mut day = 0;
    let mut month = 0;
    while month < 12 {
        table[month] = day;
        day += DAYS_IN_MONTH[month] + ((leap_year && month == 1) as i32);
        month += 1;
    }
    table
}
pub fn timestamp_to_calendar_date(timestamp: time_t) -> tm {
    let seconds_since_unix_epoch: i32 = timestamp;

    // The easy bit: seconds, minutes, hours and days don't vary in length in
    // UNIX time.

    let days_since_unix_epoch = seconds_since_unix_epoch.div_euclid(DAY_SECONDS);
    let second_in_day = seconds_since_unix_epoch.rem_euclid(DAY_SECONDS);

    const MINUTE_SECONDS: i32 = 60;
    const HOUR_SECONDS: i32 = MINUTE_SECONDS * 60;
    const DAY_SECONDS: i32 = HOUR_SECONDS * 24;
    let tm_sec = second_in_day % MINUTE_SECONDS;
    let tm_min = (second_in_day % HOUR_SECONDS) / MINUTE_SECONDS;
    let tm_hour = second_in_day / HOUR_SECONDS;

    // The hard bit: months and hence years vary in length.

    // UNIX time starts on 1970-01-01. The pattern of leap and non-leap years
    // in the Gregorian calendar resets when the year is a multiple of 400, e.g.
    // the year 2000, so let's adjust the epoch to make things easier.
    let days_since_y2k = days_since_unix_epoch - 10957;
    let cycles_since_y2k = days_since_y2k.div_euclid(CYCLE_DAYS);
    let day_in_cycle = days_since_y2k.rem_euclid(CYCLE_DAYS);

    let year_in_cycle: i32 = (YEAR_TO_DAY.partition_point(|&day| day <= day_in_cycle) - 1) as _;
    let year = 2000 + cycles_since_y2k * CYCLE_YEARS + year_in_cycle;
    let day_in_year = day_in_cycle - YEAR_TO_DAY[usize::try_from(year_in_cycle).unwrap()];
    let is_leap_year = is_leap_year(year_in_cycle);
    assert!(day_in_year < (365 + is_leap_year as i32));

    let month_to_day = if is_leap_year {
        &MONTH_TO_DAY_LEAP
    } else {
        &MONTH_TO_DAY_NONLEAP
    };
    let month_in_year: i32 = (month_to_day.partition_point(|&day| day <= day_in_year) - 1) as _;
    let day_in_month = day_in_year - month_to_day[usize::try_from(month_in_year).unwrap()];
    assert!(day_in_month < DAYS_IN_MONTH[month_in_year as usize] + is_leap_year as i32);

    // 0 = Sunday, 1970-01-01 was a Thursday
    let day_of_the_week = (4 + days_since_unix_epoch).rem_euclid(7);

    tm {
        tm_sec,
        tm_min,
        tm_hour,
        tm_mday: day_in_month + 1,
        tm_mon: month_in_year,
        tm_year: year - 1900,
        tm_wday: day_of_the_week,
        tm_yday: day_in_year,
        // This function always returns UTC
        tm_isdst: 0,
        tm_gmtoff: 0,
        // TODO: this probably shouldn't be NULL?
        tm_zone: Ptr::null(),
    }
}
#[cfg(test)]
#[test]
fn test_timestamp_to_calendar_date() {
    fn do_test(expected: &str, timestamp: time_t) {
        let tm {
            tm_year,
            tm_mon,
            tm_mday,
            tm_hour,
            tm_min,
            tm_sec,
            tm_wday,
            ..
        } = timestamp_to_calendar_date(timestamp);
        let wday = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][tm_wday as usize];
        assert_eq!(
            expected,
            &format!(
                "{}, {:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
                wday,
                tm_year + 1900,
                tm_mon + 1,
                tm_mday,
                tm_hour,
                tm_min,
                tm_sec
            )
        );
    }
    // Random tests generated with this JavaScript:
    //
    //   for (i = 0; i < 12; i++) {
    //     let timestamp = (Math.random() * 2 ** 32) | 0;
    //     console.log(
    //       "do_test(\"" +
    //       (new Date(timestamp * 1000)).toUTCString().substr(0, 5) +
    //       (new Date(timestamp * 1000)).toISOString().substr(0, 19) +
    //       "\", " + timestamp + ");"
    //     );
    //   }
    do_test("Mon, 2006-02-20T01:27:52", 1140398872);
    do_test("Tue, 2036-12-16T06:40:54", 2113022454);
    do_test("Thu, 1922-03-02T06:22:31", -1509557849);
    do_test("Wed, 1990-07-25T13:02:43", 648910963);
    do_test("Wed, 1912-12-18T20:42:53", -1799896627);
    do_test("Wed, 1990-03-28T04:47:24", 638599644);
    do_test("Thu, 2034-03-30T18:44:51", 2027357091);
    do_test("Sun, 2022-01-09T21:41:51", 1641764511);
    do_test("Fri, 2018-04-13T17:03:50", 1523639030);
    do_test("Thu, 1973-08-30T10:11:33", 115553493);
    do_test("Fri, 2005-05-27T19:45:47", 1117223147);
    do_test("Sat, 1955-03-26T20:47:45", -466053135);
}

pub fn calendar_date_to_timestamp(tm: tm) -> time_t {
    let year = tm.tm_year + 1900;
    let mut seconds = 0i64;

    // Years
    for y in 1970..year {
        let days_in_year = if is_leap_year(y) { 366 } else { 365 };
        seconds += days_in_year * 86400;
    }

    // Months
    let days_in_months_cumul = if is_leap_year(year) {
        MONTH_TO_DAY_LEAP[tm.tm_mon as usize]
    } else {
        MONTH_TO_DAY_NONLEAP[tm.tm_mon as usize]
    };
    seconds += days_in_months_cumul as i64 * 86400;

    // Days
    seconds += (tm.tm_mday as i64 - 1) * 86400;

    // Hours, minutes and seconds
    seconds += tm.tm_hour as i64 * 3600;
    seconds += tm.tm_min as i64 * 60;
    seconds += tm.tm_sec as i64;

    // Adjust for dates before 1970
    if year < 1970 {
        let mut days_before_year = 0i64;
        for y in year..1970 {
            days_before_year += if is_leap_year(y) { 366 } else { 365 };
        }
        seconds -= days_before_year * 86400;
    }

    seconds.try_into().unwrap()
}

#[cfg(test)]
#[test]
fn test_calendar_date_to_timestamp() {
    fn do_roundtrip_test(timestamp: time_t) {
        let tm_struct = timestamp_to_calendar_date(timestamp);
        let roundtripped = calendar_date_to_timestamp(tm_struct);
        assert_eq!(
            roundtripped, timestamp,
            "Roundtrip failed: original={timestamp}, after converting to tm and back={roundtripped}"
        );
    }

    let test_timestamps = [
        1140398872,  // Mon, 2006-02-20T01:27:52
        2113022454,  // Tue, 2036-12-16T06:40:54
        -1509557849, // Thu, 1922-03-02T06:22:31
        648910963,   // Wed, 1990-07-25T13:02:43
        -1799896627, // Wed, 1912-12-18T20:42:53
        638599644,   // Wed, 1990-03-28T04:47:24
        2027357091,  // Thu, 2034-03-30T18:44:51
        1641764511,  // Sun, 2022-01-09T21:41:51
        1523639030,  // Fri, 2018-04-13T17:03:50
        115553493,   // Thu, 1973-08-30T10:11:33
        1117223147,  // Fri, 2005-05-27T19:45:47
        -466053135,  // Sat, 1955-03-26T20:47:45
    ];

    for &timestamp in &test_timestamps {
        do_roundtrip_test(timestamp);
    }
}

#[cfg(test)]
#[test]
fn test_calendar_date_to_timestamp_known_dates() {
    // 1970-01-01T00:00:00 UTC
    let tm_epoch = tm {
        tm_year: 1970 - 1900,
        tm_mon: 0, // January
        tm_mday: 1,
        tm_hour: 0,
        tm_min: 0,
        tm_sec: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: Ptr::null(),
    };
    assert_eq!(calendar_date_to_timestamp(tm_epoch), 0);

    // 1970-01-02T00:00:00 UTC
    let tm_next_day = tm {
        tm_year: 1970 - 1900,
        tm_mon: 0, // January
        tm_mday: 2,
        tm_hour: 0,
        tm_min: 0,
        tm_sec: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: Ptr::null(),
    };
    assert_eq!(calendar_date_to_timestamp(tm_next_day), 86400);

    // 1972-03-01T00:00:00 UTC (a leap year)
    let tm_leap = tm {
        tm_year: 1972 - 1900,
        tm_mon: 2, // March
        tm_mday: 1,
        tm_hour: 0,
        tm_min: 0,
        tm_sec: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: Ptr::null(),
    };
    assert_eq!(calendar_date_to_timestamp(tm_leap), 68256000);

    // 1955-03-26T20:47:45
    let tm_before_epoch = tm {
        tm_year: 1955 - 1900,
        tm_mon: 2, // March
        tm_mday: 26,
        tm_hour: 20,
        tm_min: 47,
        tm_sec: 45,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: Ptr::null(),
    };
    assert_eq!(calendar_date_to_timestamp(tm_before_epoch), -466053135);
}

fn gmtime_r(env: &mut Environment, timestamp: ConstPtr<time_t>, res: MutPtr<tm>) -> MutPtr<tm> {
    let timestamp = env.mem.read(timestamp);
    let calendar_date = timestamp_to_calendar_date(timestamp);
    env.mem.write(res, calendar_date);
    res
}
fn gmtime(env: &mut Environment, timestamp: ConstPtr<time_t>) -> MutPtr<tm> {
    let tmp = *env
        .libc_state
        .time
        .gmtime_tmp
        .get_or_insert_with(|| env.mem.alloc(guest_size_of::<tm>()).cast());
    gmtime_r(env, timestamp, tmp)
}

fn localtime_r(env: &mut Environment, timestamp: ConstPtr<time_t>, res: MutPtr<tm>) -> MutPtr<tm> {
    // TODO: don't assume local time is UTC?
    gmtime_r(env, timestamp, res)
}
fn localtime(env: &mut Environment, timestamp: ConstPtr<time_t>) -> MutPtr<tm> {
    // TODO: don't assume local time is UTC?
    // This doesn't have to be a unique temporary, gmtime and localtime are
    // allowed to share it.
    gmtime(env, timestamp)
}

fn ctime(env: &mut Environment, timestamp: ConstPtr<time_t>) -> MutPtr<u8> {
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];

    // ISO C defines ctime as the textual form of localtime, including the
    // trailing newline. The time_t range used by legacy iOS stays within
    // four-digit years, so the result occupies the traditional 26-byte
    // static buffer including its NUL terminator.
    let local_ptr = localtime(env, timestamp);
    let local = env.mem.read(local_ptr);
    let weekday = WEEKDAYS[usize::try_from(local.tm_wday).unwrap()];
    let month = MONTHS[usize::try_from(local.tm_mon).unwrap()];
    let mday = local.tm_mday;
    let hour = local.tm_hour;
    let minute = local.tm_min;
    let second = local.tm_sec;
    let year = local.tm_year + 1900;
    let text = format!(
        "{} {} {:>2} {:02}:{:02}:{:02} {:04}\n",
        weekday, month, mday, hour, minute, second, year
    );
    assert_eq!(text.len(), 25);

    let tmp = *env
        .libc_state
        .time
        .ctime_tmp
        .get_or_insert_with(|| env.mem.alloc(26).cast());
    let output = env.mem.bytes_at_mut(tmp, 26);
    output[..25].copy_from_slice(text.as_bytes());
    output[25] = 0;
    tmp
}

fn mktime(env: &mut Environment, tm: MutPtr<tm>) -> time_t {
    // TODO: respect the current timezone setting
    let tm_value = env.mem.read(tm);
    let res = calendar_date_to_timestamp(tm_value);
    log_dbg!("mktime({:?}) => {}", tm_value, res);
    res
}

// sys/time.h (POSIX)

#[allow(non_camel_case_types)]
type suseconds_t = i32;

#[allow(non_camel_case_types)]
#[derive(Debug)]
#[repr(C, packed)]
pub(super) struct timeval {
    pub(super) tv_sec: time_t,
    pub(super) tv_usec: suseconds_t,
}
unsafe impl SafeRead for timeval {}

#[allow(non_camel_case_types)]
#[derive(Copy, Clone, Debug, Default)]
#[repr(C, packed)]
pub struct timespec {
    pub tv_sec: time_t,
    pub tv_nsec: i32,
}
unsafe impl SafeRead for timespec {}

#[allow(non_camel_case_types)]
#[repr(C, packed)]
struct timezone {
    tz_minuteswest: i32,
    tz_dsttime: i32,
}
unsafe impl SafeRead for timezone {}

fn gettimeofday(
    env: &mut Environment,
    timeval_ptr: MutPtr<timeval>,
    timezone_ptr: MutPtr<timezone>,
) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if !timezone_ptr.is_null() {
        env.mem.write(
            timezone_ptr,
            timezone {
                tz_minuteswest: 0,
                tz_dsttime: 0,
            },
        );
    }

    if timeval_ptr.is_null() {
        return 0; // success
    }

    let time = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap();

    let time_s_64: u64 = time.as_secs();
    let tv_sec = time_s_64 as time_t;
    if time_s_64 != tv_sec as u64 {
        log_once!("Warning: [gettimeofday] system clock is beyond Y2K38 and might confuse the app");
    }
    let tv_usec: suseconds_t = time.subsec_micros().try_into().unwrap();

    env.mem.write(timeval_ptr, timeval { tv_sec, tv_usec });

    0 // success
}

fn sleep_duration(t: timespec) -> Option<Duration> {
    // Do not normalize a wrapped frame budget into seconds of sleep.
    let ns = t.tv_nsec;
    if t.tv_sec < 0 || !(0..1_000_000_000).contains(&ns) {
        return None;
    }
    Some(Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
}

fn nanosleep(env: &mut Environment, rqtp: ConstPtr<timespec>, _rmtp: MutPtr<timespec>) -> i32 {
    if rqtp.is_null() {
        set_errno(env, crate::libc::errno::EFAULT);
        return -1;
    }
    let Some(duration) = sleep_duration(env.mem.read(rqtp)) else {
        set_errno(env, crate::libc::errno::EINVAL);
        return -1;
    };
    env.sleep(duration);
    0
}

fn strptime(
    env: &mut Environment,
    buffer: ConstPtr<u8>,
    format: ConstPtr<u8>,
    time_ptr: MutPtr<tm>,
) -> MutPtr<u8> {
    log_dbg!(
        "strptime({:?}, {:?})",
        env.mem.cstr_at_utf8(buffer),
        env.mem.cstr_at_utf8(format)
    );

    let mut time_val = env.mem.read(time_ptr);

    let mut conversation_failed = false;
    let mut buffer_char_idx = 0;
    let mut format_char_idx = 0;
    loop {
        let c = env.mem.read(format + format_char_idx);
        format_char_idx += 1;

        if c == b'\0' {
            break;
        }
        if c != b'%' {
            let mut cc = env.mem.read(buffer + buffer_char_idx);
            if isspace(env, format + format_char_idx - 1) {
                // "All ordinary characters are matched exactly with the buffer
                // , where white space in the format string will match any
                // amount of white space in the buffer."
                while isspace_inner(cc) {
                    buffer_char_idx += 1;
                    cc = env.mem.read(buffer + buffer_char_idx);
                }
                continue;
            }
            if c != cc {
                conversation_failed = true;
                break;
            }
            buffer_char_idx += 1;
            continue;
        }

        let specifier = env.mem.read(format + format_char_idx);
        format_char_idx += 1;

        let mut parse_2_digits = |range: Range<i32>| -> Result<i32, ()> {
            let mut num: i32 = 0;
            let mut chars_count = 0;
            while let c @ b'0'..=b'9' = env.mem.read(buffer + buffer_char_idx) {
                if chars_count >= 2 {
                    break;
                }
                num = num * 10 + (c - b'0') as i32;
                buffer_char_idx += 1;
                chars_count += 1;
            }
            if chars_count != 2 {
                Err(())
            } else {
                assert!(range.contains(&num));
                Ok(num)
            }
        };

        match specifier {
            b'H' => match parse_2_digits(0..24) {
                Ok(hour) => {
                    time_val.tm_hour = hour;
                }
                Err(_) => {
                    conversation_failed = true;
                    break;
                }
            },
            b'M' => match parse_2_digits(0..60) {
                Ok(minute) => {
                    time_val.tm_min = minute;
                }
                Err(_) => {
                    conversation_failed = true;
                    break;
                }
            },
            b'S' => match parse_2_digits(0..61) {
                Ok(second) => {
                    time_val.tm_sec = second;
                }
                Err(_) => {
                    conversation_failed = true;
                    break;
                }
            },
            _ => unimplemented!(
                "Format character '{}'. Formatted up to index {}",
                specifier as char,
                format_char_idx
            ),
        }
    }

    env.mem.write(time_ptr, time_val);

    if conversation_failed {
        Ptr::null()
    } else {
        (buffer + buffer_char_idx).cast_mut()
    }
}

pub fn strftime(
    env: &mut Environment,
    s: MutPtr<u8>,
    max_size: GuestUSize,
    format: ConstPtr<u8>,
    time_ptr: ConstPtr<tm>,
) -> GuestUSize {
    log_dbg!(
        "strftime({:?}, {}, {:?}, {:?})",
        s,
        max_size,
        env.mem.cstr_at_utf8(format),
        time_ptr
    );

    // TODO: support other locales
    let ctype_locale = setlocale(env, LC_CTYPE, Ptr::null());
    assert_eq!(env.mem.read(ctype_locale), b'C');

    let time_val = env.mem.read(time_ptr);

    let mut res = Vec::<u8>::new();

    let mut format_char_idx = 0;
    loop {
        let c = env.mem.read(format + format_char_idx);
        format_char_idx += 1;

        if c == b'\0' {
            break;
        }
        if c != b'%' {
            res.push(c);
            continue;
        }

        let specifier = env.mem.read(format + format_char_idx);
        format_char_idx += 1;

        match specifier {
            b'm' => {
                let month = time_val.tm_mon + 1;
                assert!((1..=12).contains(&month));
                let formatted_month = format!("{:02}", month);
                res.extend_from_slice(formatted_month.as_bytes());
            }
            b'd' => {
                let day = time_val.tm_mday; // from 1
                assert!((1..=31).contains(&day));
                let formatted_day = format!("{:02}", day);
                res.extend_from_slice(formatted_day.as_bytes());
            }
            b'H' => {
                let hour = time_val.tm_hour;
                assert!((0..24).contains(&hour));
                let formatted_hour = format!("{:02}", hour);
                res.extend_from_slice(formatted_hour.as_bytes());
            }
            b'M' => {
                let minute = time_val.tm_min;
                assert!((0..60).contains(&minute));
                let formatted_minute = format!("{:02}", minute);
                res.extend_from_slice(formatted_minute.as_bytes());
            }
            b'I' => {
                let hour12 = time_val.tm_hour % 12;
                let hour = if hour12 == 0 { 12 } else { hour12 };
                assert!((1..=12).contains(&hour));
                let formatted_hour = format!("{:02}", hour);
                res.extend_from_slice(formatted_hour.as_bytes());
            }
            b'p' => {
                let hour = time_val.tm_hour;
                let formatted = if hour < 12 { "AM" } else { "PM" };
                res.extend_from_slice(formatted.as_bytes());
            }
            b'a' => {
                let wday = time_val.tm_wday;
                assert!((0..7).contains(&wday));
                let wday_str = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][wday as usize];
                res.extend_from_slice(wday_str.as_bytes());
            }
            b'b' => {
                let mon = time_val.tm_mon;
                assert!((0..12).contains(&mon));
                let mon_str = [
                    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov",
                    "Dec",
                ][mon as usize];
                res.extend_from_slice(mon_str.as_bytes());
            }
            b'Y' => {
                let year = time_val.tm_year + 1900;
                assert!((0..=9999).contains(&year)); // TODO
                let formatted_year = format!("{}", year);
                res.extend_from_slice(formatted_year.as_bytes());
            }
            b'S' => {
                let seconds = time_val.tm_sec;
                assert!((0..=60).contains(&seconds));
                let formatted_seconds = format!("{:02}", seconds);
                res.extend_from_slice(formatted_seconds.as_bytes());
            }
            b'Z' => {
                assert!(time_val.tm_zone.is_null()); // TODO

                // TODO: return the current timezone
                res.extend_from_slice(b"GMT");
            }
            b'#' => {
                // macOS seems to skip that completly
                res.extend_from_slice(b"#");
            }
            _ => unimplemented!(
                "Format character '{}'. Formatted up to index {}",
                specifier as char,
                format_char_idx
            ),
        }
    }

    if res.len() >= max_size as usize {
        return 0;
    }

    let middle = if ((max_size - 1) as usize) < res.len() {
        &res[..(max_size - 1) as usize]
    } else {
        &res[..]
    };

    let dest_slice = env.mem.bytes_at_mut(s, max_size);
    for (i, &byte) in middle.iter().chain(b"\0".iter()).enumerate() {
        dest_slice[i] = byte;
    }

    res.len().try_into().unwrap()
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(clock()),
    export_c_func!(times(_)),
    export_c_func!(time(_)),
    export_c_func!(difftime(_, _)),
    export_c_func!(tzset()),
    export_c_func!(gmtime_r(_, _)),
    export_c_func!(gmtime(_)),
    export_c_func!(mktime(_)),
    export_c_func!(localtime_r(_, _)),
    export_c_func!(localtime(_)),
    export_c_func!(ctime(_)),
    export_c_func!(gettimeofday(_, _)),
    export_c_func!(nanosleep(_, _)),
    export_c_func!(strptime(_, _, _)),
    export_c_func!(strftime(_, _, _, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nanosleep_rejects_overrun_instead_of_normalizing() {
        let duration = |tv_sec, tv_nsec| sleep_duration(timespec { tv_sec, tv_nsec });
        assert_eq!(duration(0, -1), None);
        assert_eq!(duration(-1, 0), None);
        assert_eq!(duration(0, 1_000_000_000), None);
        assert_eq!(duration(0, 2_146_983_648), None);
        assert_eq!(duration(2, 999_999_999), Some(Duration::new(2, 999_999_999)));
        assert_eq!(duration(0, 0), Some(Duration::ZERO));
    }

    #[test]
    fn development_255_osmos_ctime_is_exported() {
        use crate::dyld::search_host_dylibs;

        assert!(
            search_host_dylibs(|dylib| dylib.function_exports, "_ctime").is_some(),
            "ctime must be available to legacy applications"
        );
    }

    #[test]
    fn development_255_osmos_ctime_formats_and_reuses_static_storage() {
        let mut env = Environment::new_fake_for_test();
        let epoch = env.mem.alloc_and_write(0 as time_t).cast_const();
        let next_day = env.mem.alloc_and_write(86_400 as time_t).cast_const();

        let first = ctime(&mut env, epoch);
        assert_eq!(env.mem.cstr_at(first), b"Thu Jan  1 00:00:00 1970\n");

        let second = ctime(&mut env, next_day);
        assert_eq!(second, first);
        assert_eq!(env.mem.cstr_at(first), b"Fri Jan  2 00:00:00 1970\n");
    }

    #[test]
    fn development_255_real_racing_timezone_globals_are_guest_values() {
        use crate::dyld::{search_host_dylibs, HostConstant};

        let mut env = Environment::new_fake_for_test();
        for symbol in ["_timezone", "_daylight"] {
            let (_, HostConstant::Custom(export)) = search_host_dylibs(
                |dylib| dylib.constant_exports,
                symbol,
            )
            .unwrap_or_else(|| panic!("missing {symbol} data export"))
            else {
                panic!("{symbol} must be a guest-addressable data export")
            };
            let address = export(&mut env);
            assert_ne!(address.to_bits(), 0);
            assert_eq!(env.mem.read(address.cast::<i32>()), 0);
        }
    }

    #[test]
    fn difftime_uses_double_precision_and_signed_order() {
        let mut env = Environment::new_fake_for_test_with_thread();
        assert_eq!(difftime(&mut env, 10, 4), 6.0);
        assert_eq!(difftime(&mut env, 4, 10), -6.0);
    }
}
