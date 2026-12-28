# Audio and MIDI

## Sound

emu-xy plays the output of the device through the default audio device. The volume starts at 70%. Use the volume knob on the device to change it.

To turn off the sound, open **Settings > Audio and MIDI** and set **Sound** to **Off**.

### Audio delay

emu-xy keeps some audio in a queue, so that a short delay on your computer does not stop the sound. The default is 80 ms.

- If the sound has gaps, increase **Audio delay**.
- If the notes come late, decrease **Audio delay**.

The **Monitors** tab shows the state of the sound in the **I/O** table. The button at the end of the tab shows this table. **Gaps in the sound** counts the times that the queue was empty. Some gaps at the start are normal.

## Play with a MIDI keyboard

Connect the keyboard, then start emu-xy. By default, emu-xy opens all MIDI inputs. **Settings > Audio and MIDI > MIDI input** selects one input, or turns MIDI off.

| MIDI message | Device |
| --- | --- |
| Notes 53 to 76 | The musical keys F3 to E5. Note 60 is C4 |
| Other notes | Ignored |
| CC 70 | Volume |
| CC 71 and CC 72 | Pitch bend down and pitch bend up |
| CC 73 to CC 78 | Controls of the device that have no known name. They have no effect that you can hear |

This is the same as a press on the keys of the device. To send MIDI to the OS itself, use the USB MIDI port.

## Use a music program

On a Mac, emu-xy can make a MIDI port with the name **OP-XY (emu)**. The port is the USB MIDI connection of the device. For an OP-1 Field, the name is **OP-1 Field (emu)**. A TX-6 makes its port when you connect it to a computer. See [TX-6](TX-6#connections).

1. Open **Settings > Audio and MIDI**.
2. Set **USB MIDI port for a DAW** to **On**.
3. Restart the device when the window asks you.
4. In your music program, select **OP-XY (emu)** as a MIDI input or output.

The factory project has the MIDI channel of each track off. Set a channel in the OS before you expect notes from the device.

Windows has no virtual MIDI ports, so this function is not available there.

## Options for the command line

| Option | Use |
| --- | --- |
| `--list-ports` | Show the names of the MIDI ports |
| `--midi-in NAME` | Open only the inputs with NAME in their name |
| `--midi-out NAME` | Send the MIDI output to the first port with NAME in its name |
| `--no-midi` | Open no MIDI ports |
| `--no-audio` | Open no audio device |
| `--audio-lead-ms N` | Set the audio delay |
| `--usb-midi` | Make the OP-XY (emu) port. This needs `--board` |
| `--usb-audio` | Play the USB audio of the device. This needs `--board` |
