//! Portable weather model for the project's weather service.
//!
//! Forecasts and air quality come from [Open-Meteo](https://open-meteo.com) and precipitation
//! radar tiles from [RainViewer](https://www.rainviewer.com); neither needs an API key. This
//! module builds request URLs and decodes responses; it performs no I/O, so the native host
//! decides how requests run (worker threads, retries, caching) and the reducer stays testable.

use ferro_contracts::Document;
use serde::{Deserialize, Deserializer, Serialize};

/// Name of the forecast provider, shown as attribution.
pub const PROVIDER: &str = "Open-Meteo";

/// Name of the radar provider, shown as attribution on the map.
pub const RADAR_PROVIDER: &str = "RainViewer";

/// Index of the radar frames currently published by the radar provider.
pub const RADAR_INDEX_URL: &str = "https://api.rainviewer.com/public/weather-maps.json";

/// Hours of hourly forecast requested from the provider.
const FORECAST_HOURS: u8 = 24;

/// Days of daily forecast requested from the provider.
const FORECAST_DAYS: u8 = 10;

/// Maximum number of places returned by a city search.
const SEARCH_RESULTS: u8 = 8;

/// A place whose weather the project follows.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WeatherLocation {
    /// City or place name.
    pub name: String,
    /// Administrative region and country, comma separated; may be empty.
    pub region: String,
    /// Latitude in decimal degrees.
    pub latitude: f64,
    /// Longitude in decimal degrees.
    pub longitude: f64,
}

impl WeatherLocation {
    /// Name followed by its region, as shown in lists.
    #[must_use]
    pub fn display_name(&self) -> String {
        if self.region.is_empty() {
            self.name.clone()
        } else {
            format!("{}, {}", self.name, self.region)
        }
    }
}

/// Sky condition derived from a WMO weather interpretation code.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Condition {
    /// Clear or mainly clear sky.
    Clear,
    /// Partly cloudy sky.
    PartlyCloudy,
    /// Overcast sky.
    Cloudy,
    /// Fog or depositing rime fog.
    Fog,
    /// Light drizzle.
    Drizzle,
    /// Rain.
    Rain,
    /// Freezing drizzle or freezing rain.
    FreezingRain,
    /// Snowfall or snow grains.
    Snow,
    /// Rain showers.
    Showers,
    /// Thunderstorm, possibly with hail.
    Thunderstorm,
}

impl Condition {
    /// Maps a WMO weather interpretation code (WW) to a condition.
    #[must_use]
    pub const fn from_wmo(code: u16) -> Self {
        match code {
            0 | 1 => Self::Clear,
            2 => Self::PartlyCloudy,
            45 | 48 => Self::Fog,
            51 | 53 | 55 => Self::Drizzle,
            56 | 57 | 66 | 67 => Self::FreezingRain,
            61 | 63 | 65 => Self::Rain,
            71 | 73 | 75 | 77 | 85 | 86 => Self::Snow,
            80..=82 => Self::Showers,
            95 | 96 | 99 => Self::Thunderstorm,
            _ => Self::Cloudy,
        }
    }

    /// Short human-readable description.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Clear => "Clear",
            Self::PartlyCloudy => "Partly Cloudy",
            Self::Cloudy => "Cloudy",
            Self::Fog => "Fog",
            Self::Drizzle => "Drizzle",
            Self::Rain => "Rain",
            Self::FreezingRain => "Freezing Rain",
            Self::Snow => "Snow",
            Self::Showers => "Showers",
            Self::Thunderstorm => "Thunderstorms",
        }
    }
}

/// Conditions at the time of the forecast.
///
/// Optional metrics are absent when the provider has no value for the location.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CurrentConditions {
    /// Local observation time, `YYYY-MM-DDTHH:MM`.
    pub time: String,
    /// Air temperature in degrees Celsius.
    pub temperature: f64,
    /// Perceived temperature in degrees Celsius.
    pub apparent_temperature: f64,
    /// Relative humidity in percent.
    pub humidity: f64,
    /// Wind speed at 10 m in kilometres per hour.
    pub wind_speed: f64,
    /// Sky condition.
    pub condition: Condition,
    /// Whether the sun is up.
    pub is_day: bool,
    /// Dew point in degrees Celsius.
    pub dew_point: Option<f64>,
    /// Cloud cover in percent.
    pub cloud_cover: Option<f64>,
    /// Sea-level pressure in hectopascals.
    pub pressure: Option<f64>,
    /// Direction the wind blows from, in degrees clockwise from north.
    pub wind_direction: Option<f64>,
    /// Wind gusts at 10 m in kilometres per hour.
    pub wind_gusts: Option<f64>,
    /// Precipitation over the preceding interval in millimetres.
    pub precipitation: Option<f64>,
    /// UV index.
    pub uv_index: Option<f64>,
    /// Visibility in metres.
    pub visibility: Option<f64>,
}

/// One hour of the hourly forecast.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct HourlyForecast {
    /// Local time, `YYYY-MM-DDTHH:MM`.
    pub time: String,
    /// Air temperature in degrees Celsius.
    pub temperature: f64,
    /// Sky condition.
    pub condition: Condition,
    /// Whether the sun is up.
    pub is_day: bool,
    /// Precipitation probability in percent.
    pub precipitation_chance: Option<f64>,
    /// Precipitation amount in millimetres.
    pub precipitation: Option<f64>,
}

/// One day of the daily forecast.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DailyForecast {
    /// Local date, `YYYY-MM-DD`.
    pub date: String,
    /// Dominant sky condition.
    pub condition: Condition,
    /// Maximum temperature in degrees Celsius.
    pub high: f64,
    /// Minimum temperature in degrees Celsius.
    pub low: f64,
    /// Maximum precipitation probability in percent, when the provider reports one.
    pub precipitation_chance: Option<f64>,
    /// Total precipitation in millimetres.
    pub precipitation: Option<f64>,
    /// Local sunrise time, `YYYY-MM-DDTHH:MM`.
    pub sunrise: Option<String>,
    /// Local sunset time, `YYYY-MM-DDTHH:MM`.
    pub sunset: Option<String>,
    /// Maximum UV index.
    pub uv_index_max: Option<f64>,
    /// Maximum wind speed in kilometres per hour.
    pub wind_max: Option<f64>,
}

impl DailyForecast {
    /// Position of the sun along today's arc at local time `time`: 0 at sunrise, 1 at sunset,
    /// below 0 before dawn and above 1 after dusk.
    #[must_use]
    pub fn daylight_progress(&self, time: &str) -> Option<f64> {
        let sunrise = minutes_of_day(self.sunrise.as_deref()?)?;
        let sunset = minutes_of_day(self.sunset.as_deref()?)?;
        let now = minutes_of_day(time)?;
        (sunset > sunrise).then(|| f64::from(now - sunrise) / f64::from(sunset - sunrise))
    }
}

/// Minutes since local midnight of a `YYYY-MM-DDTHH:MM` time.
fn minutes_of_day(time: &str) -> Option<i32> {
    let (_, clock) = time.split_once('T')?;
    let (hours, minutes) = clock.split_once(':')?;
    Some(hours.parse::<i32>().ok()? * 60 + minutes.get(..2)?.parse::<i32>().ok()?)
}

/// Current air quality.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct AirQuality {
    /// European air quality index (0–100+).
    pub european_aqi: f64,
    /// Fine particulate matter in µg/m³.
    pub pm2_5: Option<f64>,
    /// Coarse particulate matter in µg/m³.
    pub pm10: Option<f64>,
    /// Ozone in µg/m³.
    pub ozone: Option<f64>,
}

impl AirQuality {
    /// Category of the European index.
    #[must_use]
    pub fn category(&self) -> &'static str {
        match self.european_aqi {
            value if value <= 20.0 => "Good",
            value if value <= 40.0 => "Fair",
            value if value <= 60.0 => "Moderate",
            value if value <= 80.0 => "Poor",
            value if value <= 100.0 => "Very Poor",
            _ => "Extremely Poor",
        }
    }
}

/// Category of a UV index, following the WHO scale.
#[must_use]
pub fn uv_category(index: f64) -> &'static str {
    match index {
        value if value < 3.0 => "Low",
        value if value < 6.0 => "Moderate",
        value if value < 8.0 => "High",
        value if value < 11.0 => "Very High",
        _ => "Extreme",
    }
}

/// The latest precipitation radar frame.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RadarLayer {
    /// Tile URL with `{z}`, `{x}` and `{y}` placeholders, as `MKTileOverlay` expects.
    pub tile_template: String,
    /// UNIX-second instant the frame was observed.
    pub observed_at: u64,
}

/// A decoded forecast for one location.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Forecast {
    /// IANA time zone of the location, e.g. `Europe/Paris`.
    pub timezone: String,
    /// Current conditions.
    pub current: CurrentConditions,
    /// Upcoming hours, starting with the current hour.
    pub hourly: Vec<HourlyForecast>,
    /// Upcoming days, starting today.
    pub daily: Vec<DailyForecast>,
    /// Current air quality, when the air-quality service answered.
    pub air_quality: Option<AirQuality>,
    /// Latest precipitation radar frame, when the radar service answered.
    pub radar: Option<RadarLayer>,
    /// UNIX-millisecond instant at which the forecast was fetched.
    pub fetched_at_ms: u64,
}

impl Forecast {
    /// Today's forecast, when the provider returned one.
    #[must_use]
    pub fn today(&self) -> Option<&DailyForecast> {
        self.daily.first()
    }

    /// Precipitation expected over the hourly window, in millimetres.
    #[must_use]
    pub fn upcoming_precipitation(&self) -> f64 {
        self.hourly
            .iter()
            .filter_map(|hour| hour.precipitation)
            .sum()
    }
}

/// The project's persisted weather service: followed location and last forecast.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct WeatherRecord {
    /// Stable document identifier; a project stores one record.
    pub id: String,
    /// Followed location.
    pub location: Option<WeatherLocation>,
    /// Last successfully fetched forecast for `location`. A forecast cached by an older
    /// version of the model is discarded rather than failing the whole record.
    #[serde(default, deserialize_with = "lenient_forecast")]
    pub forecast: Option<Forecast>,
}

fn lenient_forecast<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Forecast>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

impl WeatherRecord {
    /// Identifier of the single weather record stored per project.
    pub const ID: &'static str = "project-weather";

    /// Creates the project's record.
    #[must_use]
    pub fn new(location: Option<WeatherLocation>, forecast: Option<Forecast>) -> Self {
        Self {
            id: Self::ID.to_owned(),
            location,
            forecast,
        }
    }
}

impl Document for WeatherRecord {
    fn id(&self) -> &str {
        &self.id
    }
}

/// Weather data restored from the project when it is opened.
#[derive(Clone, Debug, PartialEq)]
pub struct RestoredWeather {
    /// Followed location, if one was chosen.
    pub location: Option<WeatherLocation>,
    /// Cached forecast still allowed to be shown, per the host's cache policy.
    pub forecast: Option<Forecast>,
    /// Whether the cached forecast is fresh enough to skip a request.
    pub fresh: bool,
}

/// Weather portion of the application state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WeatherState {
    /// Followed location.
    pub location: Option<WeatherLocation>,
    /// Latest forecast for `location`.
    pub forecast: Option<Forecast>,
    /// Whether a forecast request is in flight.
    pub loading: bool,
    /// Last forecast failure; cleared by the next success.
    pub error: Option<String>,
    /// City search query.
    pub query: String,
    /// Places matching `query`.
    pub results: Vec<WeatherLocation>,
    /// Last search failure.
    pub search_error: Option<String>,
    /// Whether a city search for `query` is in flight.
    pub search_pending: bool,
}

impl WeatherState {
    /// Places shown in the list column: search results while searching, otherwise the followed
    /// location.
    #[must_use]
    pub fn visible_locations(&self) -> Vec<&WeatherLocation> {
        if self.query.trim().is_empty() {
            self.location.iter().collect()
        } else {
            self.results.iter().collect()
        }
    }

    /// Returns whether a city search is active.
    #[must_use]
    pub fn is_searching(&self) -> bool {
        !self.query.trim().is_empty()
    }
}

/// Open-Meteo forecast request for `location`.
#[must_use]
pub fn forecast_url(location: &WeatherLocation) -> String {
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}\
         &current=temperature_2m,apparent_temperature,relative_humidity_2m,dew_point_2m,weather_code,\
         cloud_cover,pressure_msl,wind_speed_10m,wind_direction_10m,wind_gusts_10m,precipitation,uv_index,\
         visibility,is_day\
         &hourly=temperature_2m,weather_code,is_day,precipitation_probability,precipitation\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,\
         precipitation_sum,sunrise,sunset,uv_index_max,wind_speed_10m_max\
         &timezone=auto&forecast_days={FORECAST_DAYS}&forecast_hours={FORECAST_HOURS}",
        location.latitude, location.longitude
    )
}

/// Open-Meteo air-quality request for `location`.
#[must_use]
pub fn air_quality_url(location: &WeatherLocation) -> String {
    format!(
        "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={:.4}&longitude={:.4}\
         &current=european_aqi,pm2_5,pm10,ozone&timezone=auto",
        location.latitude, location.longitude
    )
}

/// Open-Meteo geocoding request for a city search.
#[must_use]
pub fn geocoding_url(query: &str) -> String {
    format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count={SEARCH_RESULTS}&language=en&format=json",
        percent_encode(query.trim())
    )
}

fn percent_encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn value_at<T: Copy>(values: &[Option<T>], index: usize) -> Option<T> {
    values.get(index).copied().flatten()
}

/// Decodes an Open-Meteo forecast response fetched at `fetched_at_ms`.
///
/// Air quality and radar are fetched separately; attach them with [`Forecast::air_quality`] and
/// [`Forecast::radar`].
///
/// # Errors
///
/// Returns a readable message when the body is not a forecast, including provider errors.
pub fn decode_forecast(body: &[u8], fetched_at_ms: u64) -> Result<Forecast, String> {
    let api: ApiForecast =
        serde_json::from_slice(body).map_err(|error| provider_error(body, &error))?;
    let hours = &api.hourly;
    let hourly = (0..hours.time.len())
        .filter_map(|index| {
            Some(HourlyForecast {
                time: hours.time[index].clone(),
                temperature: value_at(&hours.temperature_2m, index)?,
                condition: Condition::from_wmo(value_at(&hours.weather_code, index)?),
                is_day: value_at(&hours.is_day, index)? == 1,
                precipitation_chance: value_at(&hours.precipitation_probability, index),
                precipitation: value_at(&hours.precipitation, index),
            })
        })
        .collect();
    let days = &api.daily;
    let daily = (0..days.time.len())
        .filter_map(|index| {
            Some(DailyForecast {
                date: days.time[index].clone(),
                condition: Condition::from_wmo(value_at(&days.weather_code, index)?),
                high: value_at(&days.temperature_2m_max, index)?,
                low: value_at(&days.temperature_2m_min, index)?,
                precipitation_chance: value_at(&days.precipitation_probability_max, index),
                precipitation: value_at(&days.precipitation_sum, index),
                sunrise: days.sunrise.get(index).cloned().flatten(),
                sunset: days.sunset.get(index).cloned().flatten(),
                uv_index_max: value_at(&days.uv_index_max, index),
                wind_max: value_at(&days.wind_speed_10m_max, index),
            })
        })
        .collect();
    let current = api.current;
    Ok(Forecast {
        timezone: api.timezone,
        current: CurrentConditions {
            time: current.time,
            temperature: current.temperature_2m,
            apparent_temperature: current.apparent_temperature,
            humidity: current.relative_humidity_2m,
            wind_speed: current.wind_speed_10m,
            condition: Condition::from_wmo(current.weather_code),
            is_day: current.is_day == 1,
            dew_point: current.dew_point_2m,
            cloud_cover: current.cloud_cover,
            pressure: current.pressure_msl,
            wind_direction: current.wind_direction_10m,
            wind_gusts: current.wind_gusts_10m,
            precipitation: current.precipitation,
            uv_index: current.uv_index,
            visibility: current.visibility,
        },
        hourly,
        daily,
        air_quality: None,
        radar: None,
        fetched_at_ms,
    })
}

/// Decodes an Open-Meteo air-quality response.
///
/// # Errors
///
/// Returns a readable message when the body is not an air-quality response.
pub fn decode_air_quality(body: &[u8]) -> Result<AirQuality, String> {
    let api: ApiAirQuality =
        serde_json::from_slice(body).map_err(|error| provider_error(body, &error))?;
    let current = api.current;
    let european_aqi = current
        .european_aqi
        .ok_or_else(|| "no air quality index for this place".to_owned())?;
    Ok(AirQuality {
        european_aqi,
        pm2_5: current.pm2_5,
        pm10: current.pm10,
        ozone: current.ozone,
    })
}

/// Decodes the radar provider's frame index into its most recent observed frame.
///
/// # Errors
///
/// Returns a readable message when the index is malformed or lists no frame.
pub fn decode_radar(body: &[u8]) -> Result<RadarLayer, String> {
    let api: ApiRadarIndex = serde_json::from_slice(body)
        .map_err(|error| format!("unexpected response from {RADAR_PROVIDER}: {error}"))?;
    let frame = api
        .radar
        .past
        .last()
        .ok_or_else(|| format!("{RADAR_PROVIDER} published no radar frame"))?;
    Ok(RadarLayer {
        // 256 px tiles, colour scheme 2 (universal blue), smoothed, snow shown separately.
        tile_template: format!("{}{}/256/{{z}}/{{x}}/{{y}}/2/1_1.png", api.host, frame.path),
        observed_at: frame.time,
    })
}

/// Prefers the provider's own `reason` over a JSON decoding message.
fn provider_error(body: &[u8], error: &serde_json::Error) -> String {
    serde_json::from_slice::<ApiError>(body).map_or_else(
        |_| format!("unexpected response from {PROVIDER}: {error}"),
        |api| api.reason,
    )
}

#[derive(Deserialize)]
struct ApiError {
    reason: String,
}

#[derive(Deserialize)]
struct ApiForecast {
    timezone: String,
    current: ApiCurrent,
    hourly: ApiHourly,
    daily: ApiDaily,
}

#[derive(Deserialize)]
struct ApiCurrent {
    time: String,
    temperature_2m: f64,
    apparent_temperature: f64,
    relative_humidity_2m: f64,
    weather_code: u16,
    wind_speed_10m: f64,
    is_day: u8,
    dew_point_2m: Option<f64>,
    cloud_cover: Option<f64>,
    pressure_msl: Option<f64>,
    wind_direction_10m: Option<f64>,
    wind_gusts_10m: Option<f64>,
    precipitation: Option<f64>,
    uv_index: Option<f64>,
    visibility: Option<f64>,
}

#[derive(Deserialize)]
struct ApiHourly {
    time: Vec<String>,
    temperature_2m: Vec<Option<f64>>,
    weather_code: Vec<Option<u16>>,
    is_day: Vec<Option<u8>>,
    #[serde(default)]
    precipitation_probability: Vec<Option<f64>>,
    #[serde(default)]
    precipitation: Vec<Option<f64>>,
}

#[derive(Deserialize)]
struct ApiDaily {
    time: Vec<String>,
    weather_code: Vec<Option<u16>>,
    temperature_2m_max: Vec<Option<f64>>,
    temperature_2m_min: Vec<Option<f64>>,
    #[serde(default)]
    precipitation_probability_max: Vec<Option<f64>>,
    #[serde(default)]
    precipitation_sum: Vec<Option<f64>>,
    #[serde(default)]
    sunrise: Vec<Option<String>>,
    #[serde(default)]
    sunset: Vec<Option<String>>,
    #[serde(default)]
    uv_index_max: Vec<Option<f64>>,
    #[serde(default)]
    wind_speed_10m_max: Vec<Option<f64>>,
}

#[derive(Deserialize)]
struct ApiAirQuality {
    current: ApiAirQualityCurrent,
}

#[derive(Deserialize)]
struct ApiAirQualityCurrent {
    european_aqi: Option<f64>,
    pm2_5: Option<f64>,
    pm10: Option<f64>,
    ozone: Option<f64>,
}

#[derive(Deserialize)]
struct ApiRadarIndex {
    host: String,
    radar: ApiRadarFrames,
}

#[derive(Deserialize)]
struct ApiRadarFrames {
    past: Vec<ApiRadarFrame>,
}

#[derive(Deserialize)]
struct ApiRadarFrame {
    time: u64,
    path: String,
}

#[derive(Deserialize)]
struct ApiSearch {
    #[serde(default)]
    results: Vec<ApiPlace>,
}

#[derive(Deserialize)]
struct ApiPlace {
    name: String,
    latitude: f64,
    longitude: f64,
    admin1: Option<String>,
    country: Option<String>,
}

/// Decodes an Open-Meteo geocoding response into places.
///
/// # Errors
///
/// Returns a readable message when the body is not a geocoding response.
pub fn decode_locations(body: &[u8]) -> Result<Vec<WeatherLocation>, String> {
    let api: ApiSearch =
        serde_json::from_slice(body).map_err(|error| provider_error(body, &error))?;
    Ok(api
        .results
        .into_iter()
        .map(|place| {
            let region = [place.admin1, place.country]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty() && *part != place.name)
                .collect::<Vec<_>>()
                .join(", ");
            WeatherLocation {
                name: place.name,
                region,
                latitude: place.latitude,
                longitude: place.longitude,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{
        AirQuality, Condition, WeatherLocation, WeatherRecord, decode_air_quality, decode_forecast,
        decode_locations, decode_radar, forecast_url, geocoding_url, uv_category,
    };

    const FORECAST: &str = r#"{
        "latitude": 45.75, "longitude": 4.85, "timezone": "Europe/Paris",
        "current": {"time": "2026-11-26T14:00", "interval": 900, "temperature_2m": 8.7,
            "apparent_temperature": 6.8, "relative_humidity_2m": 81, "dew_point_2m": 5.4,
            "weather_code": 3, "cloud_cover": 100, "pressure_msl": 1010.4, "wind_speed_10m": 5.2,
            "wind_direction_10m": 356, "wind_gusts_10m": 16.9, "precipitation": 0.0,
            "uv_index": null, "visibility": 31040.0, "is_day": 1},
        "hourly": {"time": ["2026-11-26T14:00", "2026-11-26T15:00", "2026-11-26T16:00"],
            "temperature_2m": [8.7, null, 7.9], "weather_code": [3, 61, 80], "is_day": [1, 1, 0],
            "precipitation_probability": [18, 40, 55], "precipitation": [0.0, 0.4, 1.1]},
        "daily": {"time": ["2026-11-26", "2026-11-27"], "weather_code": [80, 0],
            "temperature_2m_max": [9.2, 6.7], "temperature_2m_min": [6.0, 2.6],
            "precipitation_probability_max": [33, null], "precipitation_sum": [0.2, 0.0],
            "sunrise": ["2026-11-26T07:54", "2026-11-27T07:56"],
            "sunset": ["2026-11-26T17:00", "2026-11-27T17:00"],
            "uv_index_max": [1.35, 2.15], "wind_speed_10m_max": [11.5, 9.1]}
    }"#;

    #[test]
    fn forecast_decodes_metrics_and_skips_incomplete_hours() {
        let forecast = decode_forecast(FORECAST.as_bytes(), 42).expect("fixture decodes");
        assert_eq!(forecast.timezone, "Europe/Paris");
        assert_eq!(forecast.current.condition, Condition::Cloudy);
        assert_eq!(forecast.current.pressure, Some(1010.4));
        assert_eq!(forecast.current.wind_direction, Some(356.0));
        assert_eq!(forecast.current.uv_index, None);
        assert_eq!(forecast.hourly.len(), 2);
        assert_eq!(forecast.hourly[1].condition, Condition::Showers);
        assert_eq!(forecast.hourly[1].precipitation_chance, Some(55.0));
        assert!((forecast.upcoming_precipitation() - 1.1).abs() < 1e-9);
        assert_eq!(forecast.daily[1].precipitation_chance, None);
        assert_eq!(
            forecast.daily[0].sunrise.as_deref(),
            Some("2026-11-26T07:54")
        );
        assert_eq!(forecast.fetched_at_ms, 42);
    }

    #[test]
    fn daylight_progress_spans_sunrise_to_sunset() {
        let forecast = decode_forecast(FORECAST.as_bytes(), 0).expect("fixture decodes");
        let today = forecast.today().expect("fixture has days");
        assert_eq!(today.daylight_progress("2026-11-26T07:54"), Some(0.0));
        assert_eq!(today.daylight_progress("2026-11-26T17:00"), Some(1.0));
        let midday = today.daylight_progress("2026-11-26T12:27").expect("parses");
        assert!((midday - 0.5).abs() < 0.01);
        assert!(today.daylight_progress("2026-11-26T03:00").expect("parses") < 0.0);
    }

    #[test]
    fn provider_errors_surface_their_reason() {
        let error = decode_forecast(
            br#"{"error": true, "reason": "Latitude must be in range"}"#,
            0,
        )
        .expect_err("error body is not a forecast");
        assert_eq!(error, "Latitude must be in range");
    }

    #[test]
    fn air_quality_and_radar_decode() {
        let air = decode_air_quality(
            br#"{"current": {"time": "2026-11-26T03:00", "european_aqi": 23, "pm2_5": 6.5, "pm10": 7.0, "ozone": 40.0}}"#,
        )
        .expect("fixture decodes");
        assert_eq!(
            air,
            AirQuality {
                european_aqi: 23.0,
                pm2_5: Some(6.5),
                pm10: Some(7.0),
                ozone: Some(40.0)
            }
        );
        assert_eq!(air.category(), "Fair");
        let radar = decode_radar(
            br#"{"version": "2.0", "host": "https://tilecache.rainviewer.com",
                "radar": {"past": [{"time": 1, "path": "/v2/radar/a"}, {"time": 2, "path": "/v2/radar/b"}]}}"#,
        )
        .expect("fixture decodes");
        assert_eq!(
            radar.tile_template,
            "https://tilecache.rainviewer.com/v2/radar/b/256/{z}/{x}/{y}/2/1_1.png"
        );
        assert_eq!(radar.observed_at, 2);
        assert!(decode_radar(br#"{"host": "h", "radar": {"past": []}}"#).is_err());
    }

    #[test]
    fn records_from_older_versions_keep_their_location() {
        let record: WeatherRecord = serde_json::from_str(
            r#"{"id": "project-weather", "location": {"name": "Lyon", "region": "", "latitude": 1.0, "longitude": 2.0},
                "forecast": {"timezone": "Europe/Paris"}}"#,
        )
        .expect("record decodes");
        assert_eq!(
            record.location.map(|location| location.name),
            Some("Lyon".to_owned())
        );
        assert_eq!(record.forecast, None);
    }

    #[test]
    fn locations_decode_with_region_and_tolerate_no_results() {
        let places = decode_locations(
            br#"{"results": [{"name": "Lyon", "latitude": 45.75, "longitude": 4.85,
                "admin1": "Auvergne-Rhone-Alpes", "country": "France"},
                {"name": "Monaco", "latitude": 43.73, "longitude": 7.42, "country": "Monaco"}]}"#,
        )
        .expect("fixture decodes");
        assert_eq!(
            places[0].display_name(),
            "Lyon, Auvergne-Rhone-Alpes, France"
        );
        assert_eq!(places[1].display_name(), "Monaco");
        assert_eq!(
            decode_locations(br#"{"generationtime_ms": 0.5}"#).expect("empty search"),
            Vec::new()
        );
    }

    #[test]
    fn urls_encode_queries_and_round_coordinates() {
        assert!(geocoding_url(" São Paulo ").contains("name=S%C3%A3o%20Paulo&"));
        let location = WeatherLocation {
            name: "Lyon".into(),
            region: String::new(),
            latitude: 45.749_06,
            longitude: 4.847_89,
        };
        let url = forecast_url(&location);
        assert!(url.starts_with(
            "https://api.open-meteo.com/v1/forecast?latitude=45.7491&longitude=4.8479&"
        ));
        assert!(url.contains("forecast_days=10"));
        assert!(!url.contains(' '));
    }

    #[test]
    fn wmo_codes_and_uv_index_map_to_categories() {
        assert_eq!(Condition::from_wmo(0), Condition::Clear);
        assert_eq!(Condition::from_wmo(2), Condition::PartlyCloudy);
        assert_eq!(Condition::from_wmo(48), Condition::Fog);
        assert_eq!(Condition::from_wmo(66), Condition::FreezingRain);
        assert_eq!(Condition::from_wmo(86), Condition::Snow);
        assert_eq!(Condition::from_wmo(99), Condition::Thunderstorm);
        assert_eq!(Condition::from_wmo(1234), Condition::Cloudy);
        assert_eq!(uv_category(2.9), "Low");
        assert_eq!(uv_category(7.0), "High");
        assert_eq!(uv_category(11.0), "Extreme");
    }
}
