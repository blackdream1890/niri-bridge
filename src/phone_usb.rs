// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux host side of Android Open Accessory 2.0. Only the selected phone
//! receives vendor requests. Run on the USB worker, never the input event loop.
use anyhow::{Context, Result, bail, ensure};
use nusb::{
    Device, Endpoint, MaybeFuture,
    descriptors::{ConfigurationDescriptor, TransferType, language_id::US_ENGLISH},
    transfer::{Buffer, Bulk, ControlIn, ControlOut, ControlType, Direction, In, Out, Recipient},
};
use std::{collections::BTreeMap, sync::Mutex, time::Duration};

// https://source.android.com/docs/core/interaction/accessories/aoa2
const GET_PROTOCOL: u8 = 51;
const SEND_STRING: u8 = 52;
const START: u8 = 53;
const REGISTER_HID: u8 = 54;
const UNREGISTER_HID: u8 = 55;
const SET_HID_REPORT_DESC: u8 = 56;
const SEND_HID_EVENT: u8 = 57;
const IO_TIMEOUT: Duration = Duration::from_millis(100);
const BULK_LIMIT: usize = 16 * 1024;

type VidPid = (u16, u16);

// An unconfigured serial is only suitable for initial discovery. Remember the
// first unique serial across disconnects and the AOA VID/PID change. A device
// already in accessory mode cannot establish a new implicit association.
static DISCOVERED: Mutex<BTreeMap<VidPid, String>> = Mutex::new(BTreeMap::new());

fn accessory_id(id: VidPid) -> bool {
    matches!(id, (0x18d1, 0x2d00 | 0x2d01))
}

fn remember_phone(
    known: &mut BTreeMap<VidPid, String>,
    requested: VidPid,
    observed: VidPid,
    actual: String,
) -> Result<()> {
    if let Some(previous) = known.get(&requested) {
        ensure!(*previous == actual, "phone_usb_identity");
    } else {
        ensure!(
            observed == requested && !accessory_id(observed),
            "phone_usb_identity"
        );
        known.insert(requested, actual);
    }
    Ok(())
}

fn select<T>(
    devices: impl Iterator<Item = T>,
    identify: impl Fn(&T) -> (VidPid, Option<&str>),
    requested: VidPid,
    serial: &str,
    accessory: bool,
) -> Result<T> {
    let mut matches = devices.filter(|info| {
        let (id, observed) = identify(info);
        (id == requested || (accessory && accessory_id(id)))
            && (serial.is_empty() || observed == Some(serial))
    });
    let info = matches.next().context("phone_usb_unavailable")?;
    ensure!(matches.next().is_none(), "phone_usb_ambiguous");
    Ok(info)
}

fn output(device: &Device, request: u8, value: u16, index: u16, data: &[u8]) -> Result<()> {
    device
        .control_out(
            ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request,
                value,
                index,
                data,
            },
            IO_TIMEOUT,
        )
        .wait()?;
    Ok(())
}

// Accessory + ADB exposes two pairs of bulk endpoints. Never claim the ADB
// interface, detach a kernel driver or reset the active USB configuration.
fn endpoints(config: ConfigurationDescriptor<'_>) -> Result<(u8, u8, u8)> {
    let mut interfaces = config.interface_alt_settings().filter(|i| {
        i.alternate_setting() == 0 && (i.class(), i.subclass(), i.protocol()) == (0xff, 0xff, 0)
    });
    let interface = interfaces.next().context("phone_usb_interface")?;
    ensure!(interfaces.next().is_none(), "phone_usb_interface");
    let mut input = None;
    let mut output = None;
    for ep in interface.endpoints() {
        ensure!(
            ep.transfer_type() == TransferType::Bulk && ep.max_packet_size() != 0,
            "phone_usb_endpoint"
        );
        let slot = match ep.direction() {
            Direction::In => &mut input,
            Direction::Out => &mut output,
        };
        ensure!(slot.replace(ep.address()).is_none(), "phone_usb_endpoint");
    }
    Ok((
        interface.interface_number(),
        input.context("phone_usb_in")?,
        output.context("phone_usb_out")?,
    ))
}

struct Channel {
    input: Endpoint<Bulk, In>,
    output: Endpoint<Bulk, Out>,
    remainder: Vec<u8>,
}

pub struct Usb {
    device: Device,
    channel: Option<Channel>,
    registered: Vec<u16>,
}

impl Usb {
    /// The first accessory-mode open can return `phone_usb_reenumerating`.
    /// The caller retries discovery after Android changes its USB interfaces.
    pub fn open(vendor: u16, product: u16, serial: &str, accessory: bool) -> Result<Self> {
        let requested = (vendor, product);
        let info = select(
            nusb::list_devices().wait()?,
            |d| ((d.vendor_id(), d.product_id()), d.serial_number()),
            requested,
            serial,
            accessory,
        )?;
        let observed = (info.vendor_id(), info.product_id());
        let expected = info
            .serial_number()
            .filter(|s| !s.is_empty())
            .context("phone_usb_no_serial")?;
        let device = info.open().wait()?;
        // Re-read the serial through the opened handle to catch a hotplug
        // between enumeration and open, even for two phones of the same model.
        let desc = device.device_descriptor();
        ensure!(
            (desc.vendor_id(), desc.product_id()) == observed,
            "phone_usb_identity"
        );
        let index = desc
            .serial_number_string_index()
            .context("phone_usb_no_serial")?;
        let actual = device
            .get_string_descriptor(index, US_ENGLISH, IO_TIMEOUT)
            .wait()?;
        ensure!(actual == expected, "phone_usb_identity");
        if serial.is_empty() {
            let mut known = DISCOVERED
                .try_lock()
                .map_err(|_| anyhow::anyhow!("phone_usb_identity"))?;
            remember_phone(&mut known, requested, observed, actual)?;
        }

        // GET_PROTOCOL clears Android's accessory identification strings.
        // Do not repeat it on an already active accessory connection.
        if !accessory_id(observed) {
            let protocol = device
                .control_in(
                    ControlIn {
                        control_type: ControlType::Vendor,
                        recipient: Recipient::Device,
                        request: GET_PROTOCOL,
                        value: 0,
                        index: 0,
                        length: 2,
                    },
                    IO_TIMEOUT,
                )
                .wait()?;
            ensure!(protocol == 2_u16.to_le_bytes(), "phone_usb_protocol");
            if accessory {
                for (index, value) in [(0, "NiriBridge\0"), (1, "NiriBridge\0"), (3, "1\0")] {
                    output(&device, SEND_STRING, 0, index, value.as_bytes())?;
                }
                output(&device, START, 0, 0, &[])?;
                bail!("phone_usb_reenumerating");
            }
        }
        let channel = if accessory {
            let (number, input, output) = endpoints(device.active_configuration()?)?;
            let interface = device.claim_interface(number).wait()?;
            Some(Channel {
                input: interface.endpoint(input)?,
                output: interface.endpoint(output)?,
                remainder: Vec::new(),
            })
        } else {
            None
        };
        Ok(Self {
            device,
            channel,
            registered: Vec::new(),
        })
    }

    /// Register atomically from the caller's perspective. If a descriptor
    /// fails midway, unregister every ID already allocated, including that one.
    pub fn register(&mut self, descriptors: &[(u16, &[u8])]) -> Result<()> {
        ensure!(self.registered.is_empty(), "phone_usb_already_registered");
        let desc = self.device.device_descriptor();
        let packet = match (desc.usb_version(), desc.max_packet_size_0()) {
            (0x0300.., 9) => 512,
            (_, n @ (8 | 16 | 32 | 64)) => usize::from(n),
            _ => bail!("phone_usb_control_size"),
        };
        let result = register_hids(
            descriptors,
            packet,
            &mut self.registered,
            |req, id, pos, chunk| output(&self.device, req, id, pos, chunk),
        );
        if result.is_err() {
            self.unregister();
        }
        result
    }

    pub fn report(&mut self, id: u16, data: &[u8]) -> Result<()> {
        ensure!(
            self.registered.contains(&id) && (1..=4096).contains(&data.len()),
            "phone_usb_invalid_report"
        );
        output(&self.device, SEND_HID_EVENT, id, 0, data)
    }

    pub fn unregister(&mut self) {
        for id in self.registered.drain(..).rev() {
            let _ = output(&self.device, UNREGISTER_HID, id, 0, &[]);
        }
    }

    /// A timeout leaves a single read queued. Cancelling and resubmitting every
    /// poll would lose bytes in the race between the last packet and timeout.
    pub fn read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize> {
        ensure!(!buf.is_empty(), "phone_usb_empty_buffer");
        let channel = self.channel.as_mut().context("phone_usb_no_channel")?;
        if channel.remainder.is_empty() {
            if channel.input.pending() == 0 {
                channel
                    .input
                    .submit(Buffer::new(channel.input.max_packet_size()));
            }
            let Some(done) = channel
                .input
                .wait_next_complete(timeout.min(Duration::from_secs(1)))
            else {
                return Ok(0);
            };
            done.status?;
            channel.remainder.extend_from_slice(&done.buffer);
        }
        let count = channel.remainder.len().min(buf.len());
        buf[..count].copy_from_slice(&channel.remainder[..count]);
        channel.remainder.drain(..count);
        Ok(count)
    }

    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        ensure!(
            (1..=BULK_LIMIT).contains(&data.len()),
            "phone_usb_message_size"
        );
        let ep = &mut self
            .channel
            .as_mut()
            .context("phone_usb_no_channel")?
            .output;
        ensure!(ep.pending() == 0, "phone_usb_previous_write");
        let terminate = data.len() < BULK_LIMIT && data.len().is_multiple_of(ep.max_packet_size());
        // Complete a full-size final packet with a short packet so the
        // Android accessory's outstanding read can return immediately.
        for bytes in std::iter::once(data).chain(terminate.then_some(&[][..])) {
            ep.submit(bytes.into());
            let Some(done) = ep.wait_next_complete(IO_TIMEOUT) else {
                ep.cancel_all();
                bail!("phone_usb_write_timeout");
            };
            done.status?;
            ensure!(done.actual_len == bytes.len(), "phone_usb_short_write");
        }
        Ok(())
    }
}

impl Drop for Usb {
    fn drop(&mut self) {
        self.unregister();
    }
}

fn register_hids(
    descriptors: &[(u16, &[u8])],
    packet: usize,
    registered: &mut Vec<u16>,
    mut send: impl FnMut(u8, u16, u16, &[u8]) -> Result<()>,
) -> Result<()> {
    ensure!((1..=32).contains(&descriptors.len()), "phone_usb_hid_count");
    for (i, (id, desc)) in descriptors.iter().enumerate() {
        ensure!(
            (1..=4096).contains(&desc.len()) && !descriptors[..i].iter().any(|(x, _)| x == id),
            "phone_usb_descriptor"
        );
    }
    for &(id, desc) in descriptors {
        send(REGISTER_HID, id, desc.len() as u16, &[])?;
        registered.push(id);
        for (i, chunk) in desc.chunks(packet).enumerate() {
            send(SET_HID_REPORT_DESC, id, (i * packet) as u16, chunk)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn implicit_discovery_does_not_switch_to_an_unrelated_accessory() {
        let mut known = BTreeMap::new();
        let normal = (0x1234, 0x5678);
        let accessory = (0x18d1, 0x2d00);
        assert!(remember_phone(&mut known, normal, accessory, "A".into()).is_err());
        remember_phone(&mut known, normal, normal, "A".into()).unwrap();
        assert!(remember_phone(&mut known, normal, accessory, "B".into()).is_err());
        assert!(remember_phone(&mut known, normal, normal, "B".into()).is_err());
        remember_phone(&mut known, normal, accessory, "A".into()).unwrap();
    }

    #[test]
    fn selection_requires_an_unambiguous_serial_across_usb_modes() {
        let normal = (0x1234, 0x5678);
        let accessory = (0x18d1, 0x2d01);
        let choose = |devices: &[(VidPid, &'static str)], serial: &str, switch| {
            select(
                devices.iter().copied(),
                |d| (d.0, Some(d.1)),
                normal,
                serial,
                switch,
            )
        };
        assert!(choose(&[], "", true).is_err());
        let two = [(normal, "A"), (normal, "B")];
        assert!(choose(&two, "", false).is_err());
        assert_eq!(choose(&two, "B", false).unwrap(), two[1]);
        assert!(choose(&two[..1], "B", true).is_err());
        let changed = [(accessory, "A")];
        assert!(choose(&changed, "A", false).is_err());
        assert_eq!(choose(&changed, "A", true).unwrap(), changed[0]);
        assert!(choose(&changed, "B", true).is_err());
        assert!(choose(&[(normal, "A"), (accessory, "A")], "A", true).is_err());
        assert!(choose(&[((0x18d1, 0x2d02), "A")], "A", true).is_err());
    }

    #[test]
    fn only_bidirectional_accessory_bulk_is_accepted() {
        // ADB comes first here to ensure we select by class, not by order.
        let mut desc = [
            9, 2, 55, 0, 2, 1, 0, 0x80, 50, 9, 4, 0, 0, 2, 0xff, 0x42, 1, 0, 7, 5, 0x81, 2, 0, 2,
            0, 7, 5, 0x01, 2, 0, 2, 0, 9, 4, 1, 0, 2, 0xff, 0xff, 0, 0, 7, 5, 0x02, 2, 0, 2, 0, 7,
            5, 0x82, 2, 0, 2, 0,
        ];
        let parse = |d: &[u8]| endpoints(ConfigurationDescriptor::new(d).unwrap());
        assert_eq!(parse(&desc).unwrap(), (1, 0x82, 0x02));
        desc[50] = 0x03;
        assert!(parse(&desc).is_err());
        desc[50] = 0x82;
        desc[51] = 3;
        assert!(parse(&desc).is_err());
        desc[51] = 2;
        desc[38] = 0x42;
        assert!(parse(&desc).is_err());
    }

    #[test]
    fn hid_requests_use_byte_offsets_and_exact_last_packet_length() {
        let data = [0x55; 65];
        let mut registered = Vec::new();
        let mut calls = Vec::new();
        register_hids(
            &[(7, &data), (9, &[9])],
            64,
            &mut registered,
            |request, id, offset, bytes| {
                calls.push((request, id, offset, bytes.len()));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(registered, [7, 9]);
        assert_eq!(
            calls,
            [
                (54, 7, 65, 0),
                (56, 7, 0, 64),
                (56, 7, 64, 1),
                (54, 9, 1, 0),
                (56, 9, 0, 1)
            ]
        );
    }

    #[test]
    fn failed_descriptor_keeps_id_for_cleanup_and_invalid_input_never_touches_usb() {
        let mut ids = Vec::new();
        let bad: &[(u16, &[u8])] = &[(1, &[1]), (1, &[2])];
        for invalid in [bad, &[(1, &[][..])][..], &[]] {
            assert!(register_hids(invalid, 64, &mut ids, |_, _, _, _| panic!()).is_err());
        }
        assert!(
            register_hids(&[(5, &[1])], 64, &mut ids, |req, _, _, _| {
                ensure!(req != SET_HID_REPORT_DESC, "failed");
                Ok(())
            })
            .is_err()
        );
        assert_eq!(ids, [5]);
    }
}
