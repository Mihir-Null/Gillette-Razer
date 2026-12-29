//! 91-byte Razer USB HID Feature Report framing (Report ID 0x00 + 90-byte packet).

pub const REPORT_LEN: usize = 91;
pub const PACKET_LEN: usize = 90;

pub const STATUS_NEW_COMMAND: u8 = 0x00;
pub const STATUS_BUSY: u8 = 0x01;
pub const STATUS_SUCCESS: u8 = 0x02;
pub const STATUS_FAILURE: u8 = 0x03;
pub const STATUS_NO_RESPONSE: u8 = 0x04;
pub const STATUS_NOT_SUPPORTED: u8 = 0x05;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RazerPacket {
    pub status: u8,
    pub transaction_id: u8,
    pub remaining_packets: u16,
    pub protocol_type: u8,
    pub data_size: u8,
    pub command_class: u8,
    pub command_id: u8,
    pub args: [u8; 80],
    pub crc: u8,
    pub reserved: u8,
}

impl RazerPacket {
    pub fn new(tx_id: u8, command_class: u8, command_id: u8, args_slice: &[u8]) -> Self {
        let mut args = [0u8; 80];
        let len = args_slice.len().min(80);
        args[..len].copy_from_slice(&args_slice[..len]);

        let mut pkt = Self {
            status: STATUS_NEW_COMMAND,
            transaction_id: tx_id,
            remaining_packets: 0,
            protocol_type: 0,
            data_size: len as u8,
            command_class,
            command_id,
            args,
            crc: 0,
            reserved: 0,
        };
        pkt.crc = pkt.compute_crc();
        pkt
    }

    pub fn with_data_size(mut self, data_size: u8) -> Self {
        self.data_size = data_size;
        self.crc = self.compute_crc();
        self
    }

    /// XOR of packet bytes 2..=87 (remaining_packets through args[79]).
    pub fn compute_crc(&self) -> u8 {
        let raw = self.to_packet_bytes_without_crc();
        let mut crc = 0u8;
        for &b in &raw[2..88] {
            crc ^= b;
        }
        crc
    }

    fn to_packet_bytes_without_crc(&self) -> [u8; PACKET_LEN] {
        let mut buf = [0u8; PACKET_LEN];
        buf[0] = self.status;
        buf[1] = self.transaction_id;
        let rem = self.remaining_packets.to_be_bytes();
        buf[2] = rem[0];
        buf[3] = rem[1];
        buf[4] = self.protocol_type;
        buf[5] = self.data_size;
        buf[6] = self.command_class;
        buf[7] = self.command_id;
        buf[8..88].copy_from_slice(&self.args);
        buf[88] = 0;
        buf[89] = self.reserved;
        buf
    }

    /// Encode as a 91-byte Windows HID Feature Report (leading Report ID = 0x00).
    pub fn to_feature_report(&self) -> [u8; REPORT_LEN] {
        let mut report = [0u8; REPORT_LEN];
        let mut pkt = self.to_packet_bytes_without_crc();
        pkt[88] = self.compute_crc();
        report[0] = 0x00;
        report[1..REPORT_LEN].copy_from_slice(&pkt);
        report
    }

    /// Decode from a 91-byte Windows HID Feature Report.
    pub fn from_feature_report(report: &[u8; REPORT_LEN]) -> Self {
        let mut args = [0u8; 80];
        args.copy_from_slice(&report[9..89]);
        Self {
            status: report[1],
            transaction_id: report[2],
            remaining_packets: u16::from_be_bytes([report[3], report[4]]),
            protocol_type: report[5],
            data_size: report[6],
            command_class: report[7],
            command_id: report[8],
            args,
            crc: report[89],
            reserved: report[90],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_and_roundtrip() {
        // Cooling pad fan set to 1500 RPM (1500/50 = 30 = 0x001E LE -> 0x1E, 0x00)
        let pkt = RazerPacket::new(0x02, 0x0D, 0x01, &[0x01, 0x05, 0x1E, 0x00]);
        let report = pkt.to_feature_report();
        assert_eq!(report[0], 0x00);
        assert_eq!(report[2], 0x02);
        assert_eq!(report[6], 0x04); // data_size
        assert_eq!(report[7], 0x0D); // class
        assert_eq!(report[8], 0x01); // cmd
        let expected_crc = 0x04 ^ 0x0D ^ 0x01 ^ 0x01 ^ 0x05 ^ 0x1E ^ 0x00;
        assert_eq!(report[89], expected_crc);

        let decoded = RazerPacket::from_feature_report(&report);
        assert_eq!(decoded.crc, expected_crc);
        assert_eq!(decoded.args[2], 0x1E);
    }
}
