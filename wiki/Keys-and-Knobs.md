# Keys and Knobs

Press Ctrl+H to see the computer key for each key on the device.

## Mouse

| Action | Result |
| --- | --- |
| Click a key | Presses the key until you release the button |
| Drag a knob up or right | Turns the knob up |
| Drag a knob down or left | Turns the knob down |
| Click a knob | Clicks the encoder |
| Hold a knob still for 0.3 seconds | Holds the encoder down until you release the button |
| Turn the wheel over a knob | Turns that knob |
| Turn the wheel in another place on the device | Turns encoder 1 |
| Drag the volume knob | Sets the volume |

## Computer keyboard

This is the default map on a US keyboard. The letters below each key show the OP-XY key. The OP-1 Field has [its own list](#op-1-field), and so does the [TX-6](TX-6#keys).

```text
 Esc   F1   F2   F3   F4    F5   F6   F7   F8    F9  F10  F11  F12
  -    M1   M2   M3   M4    st1  st2  st3  st4   st5  st6  st7  st8

  `    1    2    3    4    5    6    7    8    9    0    -    =    Bksp
 HELP  S1   S2   S3   S4   S5   S6   S7   S8   SEQ  MIC  C#5  D#5  STOP

 Tab     Q    W    E    R    T    Y    U    I    O    P    [    ]    \
 TMPO    st9  st10 st11 st12 st13 st14 st15 st16 B4   C5   D5   E5   MIX

 Caps     A    S    D    F    G    H    J    K    L    ;    '    Enter
  -       SYN  F#3  G#3  A#3  DRUM C#4  D#4  TAPE F#4  G#4  A#4  REC

 Shift      Z    X    C    V    B    N    M    ,    .    /    Shift
 SHIFT      F3   G3   A3   B3   C4   D4   E4   F4   G4   A4   SHIFT
```

| Label | OP-XY key |
| --- | --- |
| S1 to S8 | Tracks 1 to 8 |
| M1 to M4 | The keys 1 to 4 for the pages of the track |
| st1 to st16 | Steps 1 to 16 |
| F3 to E5 | The 24 musical keys |
| SYN, DRUM, TAPE, MIX | Instrument, auxiliary, arrange and mixer |
| HELP, TMPO, SEQ, MIC | Project, tempo, players and sample |

These keys are not in the picture:

| Computer key | OP-XY |
| --- | --- |
| Space | Play |
| Left and Right | The minus and plus keys |
| Up and Down | Encoder 1 |
| Page Up and Page Down | Encoder 2 |
| Home and End | Encoder 3 |
| Insert and Delete | Encoder 4 |
| Keypad 1 to 4 | Click encoder 1 to 4 |
| Keypad 5 | COM |
| Keypad 6 | BAR |

A keyboard without a keypad has no default key for the encoder clicks, COM and BAR. Use the mouse, or set your own keys.

## OP-1 Field

The musical keys, Space, Enter, Backspace, Left, Right, Shift, the encoder keys and Keypad 1 to 5 are the same as on the OP-XY. The other keys are:

| Computer key | OP-1 Field |
| --- | --- |
| 1 to 8 | The keys 1 to 8 |
| F1 to F4 | Tape tracks 1 to 4 |
| F5, F6, F7 | Lift, drop and split |
| ` and Tab | Help and tempo |
| A, G, K and \\ | Synthesizer, drum, tape and mixer |
| 9 and 0 | Sequencer and microphone |

The light bar at the right of the case is the same as on the OP-XY. It shows levels, such as the sound level.

## Change the key map

1. Press Ctrl+K, or open the **Keys** tab.
2. Click a key or a knob on the device. To select a knob direction, click its entry in the list.
3. Press the computer key that you want. emu-xy saves the change immediately.
4. Click **Done**.

**Clear key** removes the computer key from the selection. **Reset to defaults** restores the default map. While the key editor is open, no key goes to the device.

emu-xy keeps your map in `keymap.txt` in [its own folder](Settings#folders). The map for the OP-1 Field is in `keymap-op-1-field.txt`, and the map for the TX-6 is in `keymap-tx-6.txt`. To print the map as text, use this command:

```sh
emu-xy-gui --dump-config
```

To use a different map file for one run, add `--config FILE`.

## The keyboard does not play the device

The device does not get your keys while a different part of the window has the keyboard. The bar at the bottom of the window then shows where your typing goes, for example "Typing goes to the file list, not to the device". Click the device, or press Escape.
