//! MIDI ports through midir, opened only at run time. Input messages go to a callback as raw
//! bytes, on the thread they arrive on (the window's maps them with
//! [`crate::keymap::Mapper::midi`] and sends them to the emulation thread). Output is a stub:
//! the window forwards whatever the platform's [`crate::platform::Platform::pull_midi_out`]
//! yields (the fake and the OS platform yield nothing; the guest's USB MIDI comes through
//! `Platform::pull_usb_midi`).

use midir::{MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};

const CLIENT: &str = "emu-xy";

/// The virtual source and destination `--usb-midi` creates for `model`: the guest's USB MIDI
/// function as the host computer sees it.
pub fn usb_port(model: images::Model) -> String {
    format!("{} (emu)", model.title())
}

/// Our own virtual ports are never opened as ordinary inputs or outputs: the guest's USB MIDI
/// out would come back in as key presses.
pub fn own(name: &str) -> bool {
    images::Model::ALL
        .iter()
        .any(|m| name.contains(&usb_port(*m)))
}

/// The virtual ports of `--usb-midi`; dropping them removes them.
pub struct UsbPorts {
    /// Their name.
    pub port: String,
    pub input: MidiInputConnection<()>,
    pub output: MidiOutputConnection,
}

/// Create the virtual destination (apps send to it; each message goes to `on_in`) and source
/// (the guest's USB MIDI out is sent from it), both named `port`. CoreMIDI, ALSA and
/// JACK have virtual ports (`midir::os::unix`); WinMM does not.
#[cfg(unix)]
pub fn open_usb_ports(
    port: &str,
    mut on_in: impl FnMut(&[u8]) + Send + 'static,
) -> Result<UsbPorts, String> {
    use midir::os::unix::{VirtualInput, VirtualOutput};
    let mi = MidiInput::new(CLIENT).map_err(|e| e.to_string())?;
    let input = mi
        .create_virtual(port, move |_us, msg, _| on_in(msg), ())
        .map_err(|e| format!("virtual MIDI in {port}: {e}"))?;
    let mo = MidiOutput::new(CLIENT).map_err(|e| e.to_string())?;
    let output = mo
        .create_virtual(port)
        .map_err(|e| format!("virtual MIDI out {port}: {e}"))?;
    Ok(UsbPorts {
        port: port.into(),
        input,
        output,
    })
}

/// No virtual ports on this platform.
#[cfg(not(unix))]
pub fn open_usb_ports(
    _port: &str,
    _on_in: impl FnMut(&[u8]) + Send + 'static,
) -> Result<UsbPorts, String> {
    Err(
        "--usb-midi needs virtual MIDI ports (CoreMIDI, ALSA or JACK); this platform has none"
            .into(),
    )
}

fn matches(name: &str, filter: Option<&str>) -> bool {
    filter.is_none_or(|f| name.to_lowercase().contains(&f.to_lowercase()))
}

/// The input and output port names.
pub fn port_names() -> Result<(Vec<String>, Vec<String>), String> {
    let mi = MidiInput::new(CLIENT).map_err(|e| e.to_string())?;
    let mo = MidiOutput::new(CLIENT).map_err(|e| e.to_string())?;
    let ins = mi
        .ports()
        .iter()
        .map(|p| mi.port_name(p).unwrap_or_default())
        .collect();
    let outs = mo
        .ports()
        .iter()
        .map(|p| mo.port_name(p).unwrap_or_default())
        .collect();
    Ok((ins, outs))
}

/// Connect every input port whose name contains `filter` (all when `None`); each message is
/// given to `on_in`. Returns the open connections with their names (dropping one closes it).
pub fn open_inputs(
    filter: Option<&str>,
    on_in: impl Fn(&[u8]) + Clone + Send + 'static,
) -> Result<Vec<(String, MidiInputConnection<()>)>, String> {
    let n = MidiInput::new(CLIENT)
        .map_err(|e| e.to_string())?
        .port_count();
    let mut conns = Vec::new();
    for i in 0..n {
        // A fresh client per connection: `connect` consumes it.
        let mi = MidiInput::new(CLIENT).map_err(|e| e.to_string())?;
        let Some(port) = mi.ports().get(i).cloned() else {
            continue;
        };
        let name = mi.port_name(&port).unwrap_or_default();
        if own(&name) || !matches(&name, filter) {
            continue;
        }
        let on_in = on_in.clone();
        match mi.connect(&port, "emu-xy-in", move |_us, msg, _| on_in(msg), ()) {
            Ok(c) => conns.push((name, c)),
            Err(e) => eprintln!("emu-xy-gui: MIDI in {name}: {e}"),
        }
    }
    Ok(conns)
}

/// Connect the first output port whose name contains `filter`.
pub fn open_output(filter: &str) -> Result<Option<(String, MidiOutputConnection)>, String> {
    let mo = MidiOutput::new(CLIENT).map_err(|e| e.to_string())?;
    let found = mo
        .ports()
        .into_iter()
        .map(|p| (mo.port_name(&p).unwrap_or_default(), p))
        .find(|(n, _)| !own(n) && matches(n, Some(filter)));
    let Some((name, port)) = found else {
        return Ok(None);
    };
    let c = mo
        .connect(&port, "emu-xy-out")
        .map_err(|e| format!("MIDI out {name}: {e}"))?;
    Ok(Some((name, c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_filter() {
        assert!(matches("IAC Driver Bus 1", None));
        assert!(matches("IAC Driver Bus 1", Some("iac")));
        assert!(!matches("IAC Driver Bus 1", Some("op-xy")));
        assert!(own("OP-XY (emu)") && own("emu-xy:OP-XY (emu) 128:0"));
        assert!(own("OP-1 Field (emu)") && !own("OP-1 Field"));
        assert!(!own("OP-XY"), "a real unit's port is not ours");
    }
}
