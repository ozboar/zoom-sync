//! Original Zoom75 Wireless LCD, over its wired vendor HID collection.
//! Packet layout: https://github.com/IsSuEat/zoom75-lcd-tool/blob/main/zoom75.py
use chrono::{DateTime, Datelike, Local, Timelike};
use hidapi::HidDevice;
use zoom_sync_core::{Board, BoardError, BoardInfo, HasSystemInfo, HasTime, HasWeather, Result};

pub const INFO: BoardInfo = BoardInfo {
    name: "Zoom75 Wireless",
    cli_name: "zoom75",
    vendor_id: 0x1ea7,
    product_id: 0xced3,
    usage_page: Some(0xff60),
    usage: Some(0x61),
};

pub struct Zoom75(pub HidDevice);

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0xffff;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn packet(command: u8, payload: &[u8]) -> [u8; 32] {
    let mut data = [0; 32];
    let end = 12 + payload.len();
    data[8..12].copy_from_slice(&[0xa5, command, 0, payload.len() as u8]);
    data[12..end].copy_from_slice(payload);
    let sum = data[8..end].iter().copied().fold(0u8, u8::wrapping_add);
    // MeletrixID uses a fixed terminator on the USB weather command.
    data[end] = if command == 0x3b { 0xff } else { !sum % 255 };
    data[0] = 0x1c;
    data[5] = (end + 1 - 8) as u8;
    let crc = crc16(&data);
    data[6..8].copy_from_slice(&crc.to_le_bytes());
    data
}

impl Zoom75 {
    fn send(&self, command: u8, payload: &[u8]) -> Result<()> {
        // HIDAPI requires a zero report ID before an unnumbered output report.
        let mut report = [0; 33];
        report[1..].copy_from_slice(&packet(command, payload));
        if self.0.write(&report)? != report.len() {
            return Err(BoardError::CommandFailed("incomplete device write"));
        }
        let mut reply = [0; 32];
        let count = self.0.read_timeout(&mut reply, 1000)?;
        if count != reply.len() || reply[..2] != [0x1c, 1] {
            return Err(BoardError::CommandFailed(
                "missing Zoom75 device acknowledgement",
            ));
        }
        let crc = u16::from_le_bytes([reply[6], reply[7]]);
        reply[6..8].fill(0);
        if crc16(&reply) != crc {
            return Err(BoardError::CommandFailed(
                "invalid Zoom75 device acknowledgement",
            ));
        }
        Ok(())
    }
}

impl Board for Zoom75 {
    fn info(&self) -> &'static BoardInfo {
        &INFO
    }
    fn as_weather(&mut self) -> Option<&mut dyn HasWeather> {
        Some(self)
    }
    fn as_time(&mut self) -> Option<&mut dyn HasTime> {
        Some(self)
    }
    fn as_system_info(&mut self) -> Option<&mut dyn HasSystemInfo> {
        Some(self)
    }
}

impl HasTime for Zoom75 {
    fn set_time(&mut self, time: DateTime<Local>, use_12hr: bool) -> Result<()> {
        let [year_hi, year_lo] = (time.year() as u16).to_be_bytes();
        let hour = if use_12hr {
            time.hour12().1
        } else {
            time.hour()
        };
        self.send(
            0x3f,
            &[
                0,
                1,
                year_hi,
                year_lo,
                time.month() as u8,
                time.day() as u8,
                hour as u8,
                time.minute() as u8,
                time.second() as u8,
                1,
            ],
        )
    }
}

fn weather_payload(wmo: u8, day: bool, cur: i16) -> Result<[u8; 4]> {
    let icon = match wmo {
        0 | 1 => 1,
        2 if !day => 2,
        2 | 3 => 3,
        45 | 48 => 7,
        51..=67 | 80..=82 => 4,
        71..=77 | 85 | 86 => 5,
        95 | 96 | 99 => 6,
        _ => return Err(BoardError::CommandFailed("unknown weather code")),
    };
    let magnitude = cur.unsigned_abs().min(0x7fff);
    let value = if cur < 0 {
        magnitude | 0x8000
    } else {
        magnitude
    };
    let [hi, lo] = value.to_be_bytes();
    Ok([0, icon, hi, lo])
}

impl HasWeather for Zoom75 {
    fn set_weather(&mut self, wmo: u8, day: bool, cur: u8, low: u8, high: u8) -> Result<()> {
        self.set_signed_weather(wmo, day, cur.into(), low.into(), high.into())
    }

    fn set_signed_weather(&mut self, wmo: u8, day: bool, cur: i16, _: i16, _: i16) -> Result<()> {
        self.send(0x3b, &weather_payload(wmo, day, cur)?)
    }
}

impl HasSystemInfo for Zoom75 {
    fn supports_download(&self) -> bool {
        false
    }

    fn set_system_info(&mut self, cpu: u8, gpu: u8, _download: f32) -> Result<()> {
        self.send(0x37, &[0, 0, cpu])?;
        self.send(0x38, &[0, 0, gpu])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_weather_packets() {
        let warm = weather_payload(3, true, 42).unwrap();
        assert_eq!(
            &packet(0x3b, &warm)[8..17],
            &[0xa5, 0x3b, 0, 4, 0, 3, 0, 42, 0xff]
        );
        assert_eq!(weather_payload(71, true, -7).unwrap(), [0, 5, 0x80, 7]);
    }

    #[test]
    fn original_zoom75_packets() {
        let mut expected = [0; 32];
        expected[..16]
            .copy_from_slice(&[28, 0, 0, 0, 0, 8, 0x3f, 0xc2, 165, 55, 0, 3, 0, 0, 45, 0xf3]);
        assert_eq!(packet(0x37, &[0, 0, 45]), expected);
        expected[..23].copy_from_slice(&[
            28, 0, 0, 0, 0, 15, 0xf2, 0x72, 165, 63, 0, 10, 0, 1, 7, 234, 12, 12, 14, 59, 23, 1,
            0xa6,
        ]);
        assert_eq!(
            packet(0x3f, &[0, 1, 7, 234, 12, 12, 14, 59, 23, 1]),
            expected
        );
    }
}
