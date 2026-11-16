# Experimental USB2404 transport

This feature belongs to PythonVNATest. NI remains the initial backend; idle
automatic discovery can select USB as described below. USB uses
the existing NetDAQ backend with `transport="usb"`; it does not use TCP ports.
No third-party Python package, vendor 32-bit DAQ DLL, firmware loader or driver
installer is introduced. Optional file metadata extensions are described below.

## Access

In **File / Device connection** select `netdaq`, then the
`USB2404V10 (0547:1003)` transport. IP/port controls are disabled for USB.
Device index starts at zero. An empty profile field allows read-only probing,
not Inst/Avg/Record. In addition to independently verified profiles, the explicit
DASP parameter compatibility path below permits nominal-voltage acquisition.
Newly created compatibility profiles can opt into the qualified voltage/DC and
IEPE selector described at the end of this document. This does not certify
absolute voltage calibration, IEPE current or the charge-input setting.
Connection settings are remembered without changing
the NI startup default. Physical query numbers are explicit; do not infer real
channel count from the range of indices that answer queries.

```powershell
.\.venv\Scripts\python.exe -m python_vna.app --probe-netdaq-json --netdaq-transport usb --netdaq-probe-channels 0,1,2,3
```

The driver must already provide the process-bitness `libusb0.dll` in the Windows
system directory. Only USB2404V10, interface 0/alternate 0 and the observed bulk
endpoint layout (08 OUT, 86 command IN, 82 data IN) are accepted. No automatic
SET_CONFIGURATION/reset is sent, so a read-only probe cannot reset acquisition.

## Verified profile additions

Use the [NetDAQ profile contract](NETDAQ.md), with these USB-specific constraints:

- `transport`: `usb` (TCP profiles without this key remain backward compatible).
- `firmware_hex`: exact checked seven-byte `!V` reply; both firmware and device
  descriptor must match before any acquisition configuration is written.
- `stream_format`: `raw32`, ADC width 24, container width 4, path byte 4.
- `divisor_offset`: zero; the first four InitAD bytes are BIG-endian. Other
  InitAD bytes are captured unchanged. Its little-endian channel mask must agree
  with the ascending, independently verified physical stream order (0..3 only).
- Legacy channels have exactly ONE fixed range/coupling option with captured
  `configuration_hex`. Without explicit `mode_control="usb2404_coupling"`,
  USB does not write `!C`, even for type 0/6/8. Current
  reported type/configuration must match. The configuration length comes from
  `!A`; `!B` must return exactly that many bytes after the channel echo.
  Range/coupling and IEPE are read-only. Opt-in channels instead have the two
  checked DC=00 / IEPE=01 options; voltage range remains fixed.
- `volts_per_count`, `zero_count`, physical mode/supply, maximum sample rate and
  channel order MUST come from independent calibration/qualification, not from
  a convenient descriptor ratio or a successful protocol acknowledgement.

No real verified profile is shipped. Test fixtures clearly identify themselves
as synthetic and are never used for hardware tests. Hardware trigger and AO
remain disabled; host triggering is described below. Once a real profile is qualified, the same Inst/Avg/overlap,
Record, engineering-unit processing and VNA provenance paths are used.

## State, buffers and ownership

The native handle, commands, pending read and cleanup stay on one worker thread.
UI Stop only sets an event. There is at most one process-local USB lease, so a
connection probe cannot open/re-enumerate a handle while acquisition owns it.

Before sending Start, the transport marks the device as possibly running. ANY
unconfirmed Start (including a valid rejection) or Stop is latched. Only a
checked `!POK` clears the latch. Close attempts Stop for both running AND unknown
states; cleanup failure raises an explicit error rather than silently declaring
success. Repeated Start is refused until Stop is confirmed.

Samples are signed little-endian int32 containers, not compact three-byte data.
Incomplete bytes/channel scans are retained across USB transfers until a full
frame can be reconstructed. Polling `usb_reap_async_nocancel` does not reissue or
discard a pending read. Normal Stop drains the single short pending block
(approximately 100 ms at qualified rates), without submitting another one. This
avoids the old driver abort path for normal free-run acquisition. If that drain
cannot finish within one second, abort is attempted and its completion must be
confirmed before buffers are freed.
If the native driver cannot confirm cancellation, the buffer/context/lease are
retained and access is blocked until application/device recovery; forcibly
destroying an in-flight native buffer is not safe. Driver calls can themselves
hang on a broken kernel driver; this cannot be guaranteed away in-process.

The ABI structures are BYTE-PACKED, including `usb_device` and `usb_bus`, not
only the 18-byte USB descriptor. On x64 `descriptor` starts at 536 and `config`
at 554, not 560. We do not dereference the config pointer to guess settings.
See the upstream [libusb-win32 header](https://github.com/mcuee/libusb-win32/blob/master/libusb/src/lusb0_usb.h)
and [async implementation](https://github.com/mcuee/libusb-win32/blob/master/libusb/src/windows.c).

## Hardware evidence, 2026-10-30

Read-only queries with the product transport returned:

```
USB product: USB2404V10; manufacturer: USBACQ; VID/PID: 0547/1003
firmware:   2156070200800d (2.0)
descriptor: 21442100011804040001f400ffffd8f000002710ff800000007fffff000081160d
types:      ch0..ch3 = 0
config:     ch0..ch3 = 06 / 01 / 01 / 01
```

Two short raw-count captures used divisor 64 (1000 Hz) and mask 0x0f. Each
returned 4096 samples/channel. Host timing after the first block measured
999.991 and 999.922 samples/s/channel. Both received checked Stop replies and
reopened successfully; channel configuration was unchanged before/after.
Negative int32 samples were observed (e.g. ch0 minimum -27788), supporting
sign-extension in the 32-bit container. No volts or EU amplitude is asserted.

After reconnecting the device, 100 hardware open/configure/start/stop/close
cycles completed in 22.39 seconds: 10 immediate Stops, 5 Stops requested during
reading, and 85 sampled cycles (21760 returned samples/channel in total). All
100 received checked `!POK`. No channel configuration commands were issued.
An earlier trial with a 4096-byte pending read showed that this installed
driver's abort did NOT produce a completion notification within two seconds;
the fail-closed guard reported an error instead of freeing that buffer. The
routine Stop path was then changed to short-block drain and revalidated above.
Forced-abort success on this driver is NOT claimed; an unconfirmed abort still
requires recovery rather than silent restart.

Five additional Stops used the backend's 1536-byte native buffer at 1000 Hz /
four streams. Two had a native read still pending when the worker observed Stop.
All completed with `!POK`; request-to-confirmation was 31.5..45.6 ms in this short
test. This is measured evidence for this configuration, not a universal latency
guarantee for other sampling rates or a failing driver.

These checks do NOT qualify physical channel mapping, electrical range,
IEPE/current, amplitude/phase calibration or absence of device-side sample loss.
There is no known hardware sequence counter: provenance explicitly records
`stream_continuity_verified=false`. At least 13 hours of sustained Record and
known-source comparison remain pending. Do not deploy for engineering amplitude
measurements until the real profile has been independently qualified.

## Offline protocol alignment, 2026-11-02

Reviewed external references (not imported or executed by the product):

```text
PROTOCOL_USB.md SHA-256:
e0652c70ca47cfaa16cd32e02b956352720c4b492b7d70aaf556187df61ec2dd
netdaq_usb.py SHA-256:
0dba48e0e6c73767788a803c2dca54f617d2d2a64bca11b5e48c964966359d85
```

The hardware is unavailable for this revision. New coverage uses injected USB
test doubles only; it does not constitute additional hardware acceptance.

- `desc[3]` is the reported channel count, not the stream container width.
  Samples remain signed little-endian int32 with a 24-bit ADC range. Queries,
  profiles and InitAD masks must stay within the reported physical count
  (at most four for this product).
- Probe JSON includes `usb_descriptor` with nominal voltage/ADC ranges and the
  derived nominal V/count. Its `calibration_verified=false` is deliberate:
  matching DASP's software conversion is not independent electrical calibration.
  The earlier NI/DASP voltage discrepancy remains unresolved. Acquisition still
  requires a verified profile; descriptor ratios never become a default profile.
- USB timing is separate from TCP timing. Selectors `0x86/87/88/89/8A` use
  64000/100000/48000/1000000/96000 Hz. Only `0x82` has the additional divisor
  factor of two. Zero selectors are normalized to `0x81`, as in device
  enumeration; other default branches use half the descriptor's maximum rate.
  `0x83` has no verified InitAD sequence and is rejected.
- Divisor calculation truncates after adding 0.4. Zero/overflow divisors are
  rejected before opening the device, and actual rates feed frames and storage.
- USB profile matching checks firmware as well as the descriptor.

The reference's unconditional `SET_CONFIGURATION` on open is not adopted:
read-only probing must not reset a device. The existing checked interface claim,
descriptor validation, Stop ownership and native-buffer quarantine remain.
Digital I/O and channel writes are not enabled by this revision.

Validation: 111 USB/TCP/settings tests passed. The required
`powershell -NoProfile -File scripts\test_vna_product.ps1 -Product python_vna_test`
completed with 530 tests passed, including the shared format and acquisition UI
regressions. No device was accessed during these tests.

## IEPE software path, offline

This section describes the original fixed-profile path. See the 2026-11-12
follow-up below for opt-in USB mode selection. In the original path,
USB IEPE is a qualified channel interpretation, not a writable coupling index.
A profile can use `input_mode="iepe"` with the actual observed vendor type
(including type 0 if independently established). Type 0 by itself proves
nothing about IEPE support.

Optional channel fields:

- `iepe_supply`: `device_fixed`, `external`, or `unspecified`. Fixed means
  independently confirmed device excitation; external means an independently
  confirmed external conditioner. Neither value causes an excitation command.
- `iepe_current_ma`: known positive current, or null/zero for unknown current.
  Unknown current is accepted for USB only when the supply is explicitly fixed
  or external. It never falls back to NI's 2.1 mA default.
- Existing profiles with a known positive current remain compatible; omitted
  supply is recorded as unspecified, rather than inferred from the vendor type.

The channel editor shows enabled IEPE and current as read-only. Unknown current
is displayed as unconfirmed; `ChannelConfig.iepe_current_ma=0` is its storage
sentinel, not a claim of zero excitation. Provenance retains JSON null and the
supply source. Changing labels, units or sensitivity does not turn excitation on.
Coupling and voltage range still use the single qualified, captured option.
IEPE does not add per-frame mean subtraction or discard startup frames.

The backend returns volts, and the existing display/analysis chain applies
sensor sensitivity once. DASP's mV/EU sensitivity is reciprocal to EU/Volt:
for 51.567 mV/(m/s^2), enter `1000 / 51.567` EU/Volt, not 51.567.
No sensor coefficient is applied in the wire decoder.

Frame/VNA provenance records supply source, known/unknown current and units.
The optional NetDAQ JSON extension also preserves IEPE independently of AC
coupling, plus exact sensitivity, without changing MATLAB-era fields. Older
files without the extension retain their original fallback behavior.
Record obtains provenance before its first sample; binary manifests and text
headers retain it without changing sample columns or binary layout.

No real IEPE hardware profile, current switch, excitation command or sensor-fault
detection is shipped. Fixed excitation, external supply, current magnitude,
coupling and actual electrical response still need hardware qualification.

Validation on 2026-11-02: the PythonVNATest product command completed with
554 passed; VIanalysis completed with 455 passed and one skipped. Coverage
includes mixed voltage/IEPE channels, unknown current, unchanged TCP current
requirements, sensitivity applied once, VNA state/precision round-trip, and
Record manifest/text-header provenance with voltage-only sample storage.
All USB operations used injected test doubles; no hardware was accessed.

## Offline tools (2026-11-03)

The acquisition window's File menu now includes:

- **Import DASP channel parameters**: preview `Channel.ini` or `CH n.par`,
  then apply checked channels' labels, enabled flags, units and EU/Volt.
  Sensitivity in mV/EU becomes `1000 / (sensitivity * Gain * External_gain)` EU/Volt.
  Unmatched sensitivity/measurement units, virtual channels, negative polarity,
  and extra calibration curves are reported and skipped. Valid channels in the
  same file remain available. Offset compensation, hardware gain commands, coupling,
  auto-range and IEPE are not imported or inferred.
- **Offline replay data file / recording folder**: select VNA/MAT time data,
  a DASP `CH n.par`/`.sts` pair or measurement folder, or a continuous recording
  folder, `manifest.json`, closed `.bin`, `.dat` or `.zip` segment.
  Press Inst/Avg/Stop as for acquisition. Replay is explicitly non-hardware,
  never turns the connection lamp green, and does not enable AO.
- **Acquisition quality report**: after stopping, inspect/export a UTF-8-BOM
  JSON report with per-channel DC, RMS, AC RMS, min/max, peak-to-peak,
  invalid-sample count, near-range fraction and delivered-frame throughput.
  Statistics do not modify signal data or diagnose an IEPE sensor as disconnected.

The device connection dialog's **Profile preview / validation** works without
an address or hardware. It shows model, transport, stream format, sampling limit,
channel mapping, voltage conversion and known/unknown IEPE supply/current. Passing
this file check does not establish physical calibration or qualify a new device.

### Replay boundaries

Binary continuous data is read in bounded, read-only memory-mapped blocks.
Text/ZIP records are streamed using the existing DAT reader. VNA replay reuses
the legacy loader and has a 256 MiB input-file limit. A replay never rewrites its
source. Channel order and declared sample rate are retained; no resampling,
automatic baseline subtraction, zero filling or startup-frame rejection is used.
End of a finite replay is reported as completion; malformed or truncated data
is an error. Playback pacing is cancellable rather than an uninterruptible sleep.

The final short block is preserved for Inst/Record. Avg reports that a short
tail cannot participate in a fixed-length spectral average; it does not pad
samples or alter the source. Replay blocks are limited to 64 MiB.

DASP replay supports signed little-endian int32 containers of 24-bit ADC counts.
Its `.par` range endpoints are converted from the declared voltage units to
volts. Old zero compensation and sensor calibration are not applied to this
raw-voltage replay. The channel importer can separately apply validated sensor
units. The declared DASP sample rate is not independent evidence of its physical
output clock, and replay is not a solution to the deferred 1 V saturation issue.

Command-line entry:

```powershell
.\.venv\Scripts\python.exe -m python_vna.app --backend replay --replay-path "D:\record\manifest.json"
```

### Host trigger

A qualified NetDAQ profile permits **host software triggering**, not vendor
hardware-trigger commands. The source must be enabled and Abs Level must be
positive. A trigger occurs when a finite voltage leaves the `(-level, +level)`
window, including negative excursions. A sustained out-of-window level does not
produce repeated triggers until the input re-enters the window.

Every Frame/Manual Arm rearm per record; 1st Frame/1st-Manual Arm wait only for
the first event. Existing Manual Arm UI state still controls arming. Signed
Delay remains a percentage of frame length: negative values retain pretrigger
history, zero starts at the crossing, positive values start after it. The
display's time starts at zero. Trigger wait has a deadline and Stop polling;
history is bounded and channels remain synchronized. Too-early crossings without
enough prehistory cannot form a complete record. No valid startup frames are
unconditionally discarded.

Inst and Record use free-run; Avg uses the existing host averaging, overload
and double-hit pipeline. Separate triggered records are not combined by the
continuous-stream overlap buffer. NI's hardware trigger and overlap path are
unchanged. No additional `!C`, trigger command, gain or IEPE command is sent.

### Recording failures

Record rejects changed channel order or sample rate rather than silently
mislabeling data. A failed frame write attempts to truncate the partial frame
back to the last committed boundary. Flush/close failures still release the
file and attempt to mark the manifest incomplete. If the filesystem cannot even
write a manifest, the close error is surfaced; the previous manifest remains
the recovery point.

Offline stress coverage includes a virtual 13-hour/78-segment clock, bounded
memory, injected slow/full-disk writes, flush failure, stream interruption,
100 replay restarts, cross-block triggers and cancelled reads. Virtual time and
test doubles do not establish 13-hour physical USB stability, calibrated
amplitude, hardware gain ranges or actual IEPE electrical behavior.

## Revised DASP conversion evidence (2026-11-03)

Reviewed `D:\AI_test\claude\DASP\_ana\PROTOCOL_USB.md`, SHA-256:

```text
a3c68eb71d0f6f75089eb7dd7b130ba3523cedfa6c6f068d4ea897bfa00cde3a
```

The revised sections 3.1/3.2/3.4 provide consistent software-conversion evidence:
declared mV units in `.par` and the DASP language resource, plus signed ADC
samples in saved recordings. They establish the nominal conversion used by
DASP for the observed configuration, not an independent electrical calibration:

```text
volts = counts * 10 / 8388608
EU/Volt = 1000 / (Sensitivity_mV_per_EU * Gain * External_gain)
```

DASP raw replay now uses the number of ADC codes (`high - low + 1`), rather
than an inclusive-endpoint interpolation. Zero code is exactly 0 V, negative
full code is -10 V, and positive full code is `10 - 10/8388608` V. The earlier
endpoint interpolation added approximately half an LSB near zero; it could
not account for the reported order-of-magnitude discrepancy.

Gain and External gain are applied once in imported EU/Volt, with their
declared values visible in its tooltip. They are not applied in raw-voltage
replay or sent as hardware settings. The gain-divisor convention is based on
the documented DASP convention; non-unity physical gain still needs comparison.
`Inner gain` is not silently interpreted as `Gain` when non-unity.

Read-only verification against the installed DASP data found 42 `.par` files,
all with the same ADC interval and +/-10000 mV declaration. All declared Gain=1;
External gain was 1 or 10. Five CH1 recordings were also streamed:

| Measurement on 2026-10-30 | Mean reconstructed V | Positive full-code fraction |
| --- | ---: | ---: |
| 15-41-12 | 4.1717230919 | 0 |
| 15-47-25 | 4.1742877877 | 0 |
| 15-47-56 | 9.9999879088 | 0.9999989101 |
| 15-55-03 | 9.9999988079 | 1 |
| 16-07-04 | 9.9999988079 | 1 |

The later files already contain full positive ADC code; changing display
scaling cannot recover their signal. Saved parameters alone cannot distinguish
an actual overrange input, an open biased input, an undocumented hardware mode,
or another acquisition fault. Do not infer a specific electrical cause.

The DASP rate declaration remains unqualified: its saved 128000 Hz is not
automatically treated as a verified output clock. Replay provenance now
distinguishes `playback_sample_rate` from `actual_sample_rate` (null for this
unverified DASP path), retaining the explicit rate warning and conversion basis.
No timestamps are silently reinterpreted as 64000 Hz.

Two reference-document statements are not adopted as hardware conclusions:

- Section 9.3's generic claim that auto-range changes Voltage from/to is not
  evidence of such a change on this card; the inspected records show none.
  Conversely, unchanged `.par` declarations do not prove every opaque `!C`
  value has no effect on hardware gain.
- Section 7.2's claim that Stop replies mix with samples on the same IN
  endpoint conflicts with the separately observed 0x86 reply / 0x82 sample
  endpoints. The previously validated single-owner Stop/drain sequence remains.

IEPE switching/current, opaque channel bytes, physical channel mapping,
non-unity hardware gains, high-rate throughput and long-run continuity remain
hardware acceptance items. This update does not manufacture a verified device
profile, remove profile matching, issue `!C`, reset the USB configuration, or
subtract stored zero drift. It changes no shared analysis/storage modules.

## Reconnected hardware acceptance (2026-11-11)

The connected USB2404V10 reports the same descriptor and firmware 2.0 as above.
Its four channel types remain 0. Current opaque configurations are now
`07 / 01 / 01 / 01`; the earlier CH1 value was `06`. Neither byte is interpreted
as a gain, coupling or IEPE setting. All tests leave these bytes unchanged.
Windows also enumerates NI USB-6000 as Dev4; this establishes neither shared
signal wiring nor an independent voltage reference.

`python_vna.daq.usbdaq_validation` provides reproducible transport checks.
Default invocation sends only descriptor, firmware and channel queries:

```powershell
.\.venv\Scripts\python.exe -m python_vna.daq.usbdaq_validation --output .\tmp_usb_probe.json
```

An explicit nonzero duration enables the existing checked InitAD/Start/Stop
sequence. It does not load a synthetic profile or relax the application's
independent-profile requirement:

```powershell
.\.venv\Scripts\python.exe -m python_vna.daq.usbdaq_validation --seconds 6 --sample-rate 2560 --output .\tmp_usb_capture.json
.\.venv\Scripts\python.exe -m python_vna.daq.usbdaq_validation --seconds 0.064 --sample-rate 1000 --cycles 100 --output .\tmp_usb_cycles.json
```

The report file must be new and its directory writable before hardware opens.
Each completed cycle is flushed to JSON. Reports retain descriptor/configuration
snapshots, selected wire order, ADC limits, nominal voltage/DC/RMS/rail statistics,
Stop acknowledgement and transport release state. Invalid signed 24-bit data,
configuration drift, cancellation and failed cleanup cannot be reported as
ordinary capture success. Statistics use bounded blocks, without startup
discard or DC subtraction. Voltage conversion is explicitly uncalibrated.

Real four-channel results:

| Requested samples/s/channel | Divisor-derived samples/s/channel | Delivered samples/channel | Host delivery estimate |
| ---: | ---: | ---: | ---: |
| 1000 | 1000 | 6000 | 996.79 |
| 2560 | 2560 | 15360 | 2559.94 |
| 10000 | 10666.6667 | 64000 | 10580.55 |
| 25600 | 32000 | 192000 | 31914.09 |
| 64000 | 64000 | 384000 | 63998.98 |

Each row is a six-second data window. Delivery estimates exclude the first
returned frame but include transfer/frame boundary quantization; they are not
an independent clock calibration. A requested rate is not silently reported
as the actual divisor-derived rate. All five runs had checked Stop replies,
unchanged configuration and no full-code samples in the captured data.

An additional 100 open/query/InitAD/Start/read/Stop/close cycles at 1000 Hz
passed. Thirty cancellation tests at 1000 and 32000 Hz requested Stop 0,
20 or 200 ms after checked Start, five repetitions each. Only the owner thread
called native APIs; the timer thread set the Stop event. Every case received
checked Stop acknowledgement and closed the transport. The slowest measured
request-to-close time was 87.4 ms. No quarantined pending transfer was needed.
These are transport checks, not acceptance of the GUI acquisition workflow.

Local detailed reports are `tmp_usb_validation_20261111_100_cycles.json`,
`tmp_usb_validation_20261111_rate_*.json` and
`tmp_usb_validation_20261111_pending_stop.json` in the feature worktree.
They are intentionally ignored test artifacts.

Physical input identification, comparison against a shared NI-measured signal,
electrical range/gain, IEPE supply/current and channel-mode qualification remain
open. No real qualified profile is generated. Inst/Avg/trigger/rejection/Record
GUI acceptance and a physical 13-hour recording remain gated by those facts;
short successful reads do not certify amplitude, frequency accuracy, sample
continuity or long-duration stability.

## DASP parameter compatibility and CH1 sensor check (2026-11-11)

An explicit compatibility option now reuses original DASP declarations instead
of asking the operator to recreate an electrical calibration. In
**File / Device connection**, select NetDAQ / USB and choose
**From DASP parameters / USB compatibility**. Select `Channel.ini` or a saved
`CH n.par`, review the read-only probe and save a separate JSON profile.
This never rewrites the vendor source file.

The generated profile has `verified=false`, `qualification=dasp_parameters`
and a source snapshot with SHA-256. It requires the captured four-channel
USB2404V10 / firmware 2.0 / nominal +/-10 V layout. It retains all four opaque
configuration bytes and checks them again before Start, including host-disabled
channels. It uses the original signed 24-bit nominal conversion,
`10 / 8388608` V/count, and divisor-derived actual sampling rate. Out-of-range
signed 24-bit data is an error.

This path does not establish a hardware gain table, IEPE supply/current or
physical coupling. The profile's `dc` means that software preserves raw DC;
it is not a claim that the frontend is DC coupled. UI controls and provenance
explicitly show these facts as unknown/read-only. Raw voltage and unverified
calibration status survive VNA and Record persistence. No `!C`, zero-drift
subtraction or startup frame discard is introduced.

Valid sensor coefficients are imported once as host EU/Volt settings. The
source inspected on this date has an inconsistent CH1 force-sensor unit, so
that entry is skipped with an explanation; CH2--4 acceleration entries remain
available. The separate sensor import preview shows the transducer identifier
and lets the operator select a destination channel. Thus an accelerometer's
saved CH2 parameters can explicitly be assigned to current CH1, without
reinterpreting hardware bytes. Duplicate destination selections are refused.
Ordinary refreshes do not replace subsequent user sensitivity edits.

Real compatibility-backend checks completed at 2560 samples/s:

- Inst and three-count Avg were saved and read back as VNA. Four enabled
  channels produced `ai0->ai1`, `ai0->ai2`, `ai0->ai3` FRF keys during Avg.
- Record wrote and reread 7680 samples/channel across five binary segments.
  The completed manifest retained source/configuration provenance.
- Eighteen backend Stop/release trials at 2560 and 32000 samples/s, with
  requests 0, 20 or 200 ms after Start, all completed. The largest observed
  request-to-release latency was 94.46 ms.

The operator subsequently connected an IEPE accelerometer to CH1. An
eight-second transport capture and a thirty-second CH1-only Record returned
no full-code samples and stopped cleanly. The latter contained 76800 samples,
mean -0.02999997 V, AC RMS 0.06875144 V, minimum -0.86326122 V and maximum
0.65004706 V, using the nominal voltage conversion. Its binary data was read
back in full. These values describe that particular physical input period;
they do not identify IEPE current or independently certify voltage accuracy.

Three-count software-triggered Avg was also exercised with Delay -25%, 0%
and +25% of a 1024-sample frame. Reported event offsets were +256, 0 and -256
samples respectively; plotted time started at zero in each case. Smart-hit
selection was disabled for this conventional Avg test. Each result was saved
and loaded with identical raw time samples and only CH1 enabled.

The operator specified the connected sensor sensitivity as **5 V/g**. This
corresponds to **0.2 g/V**, or **1.96133 (m/s^2)/V** with standard gravity
9.80665 m/s^2. This replaces the old force-sensor setting for the current
sensor; it must not be inferred from that old DASP CH1 entry.

A further ten-second Record with that coefficient contained 25600 CH1 samples,
no invalid or full-code samples, nominal voltage limits -5.795362..7.084183 V
and AC RMS 0.576231 V. The Record reader and VNA reader both recovered the
1.96133 engineering factor. Loading the saved VNA through the main plotting
path was checked against raw volts times this factor, confirming one
engineering conversion. A local plot and `acceptance.json` are retained in
`tmp_dasp_live_20261111/iepe_5Vg/`. None of these checks measures IEPE current.

Detailed local artifacts are under `tmp_dasp_live_20261111/`, including the
unverified compatibility JSON, VNA files, Record manifests and trigger reports.
They are ignored measurement artifacts, not shipped verified device profiles.
Electrical gain/IEPE qualification, shared-signal reference comparison and
physical 13-hour continuous acquisition remain separate acceptance items.

Final product validation:
`powershell -NoProfile -File scripts\test_vna_product.ps1 -Product python_vna_test`
passed all 650 tests. This change adds no shared analysis/storage module change,
new dependency, version bump or packaged release.

## Optional streaming software DC removal (2026-11-11)

**File / Automatic DC removal** opens a per-channel enable/cutoff dialog for
NetDAQ USB/TCP and offline replay. It is disabled for NI, which retains its
existing hardware coupling path. Settings initially defaulted to disabled and
0.1 Hz; the cutoff default was changed to 0.7 Hz on 2026-11-12. Explicit values
in existing saved configurations remain unchanged.
The acquisition layout and MATLAB-style channel matrix are unchanged.

Enabled channels use a first-order Butterworth high-pass in voltage units,
before software triggering, overlap, modal rejection, FFT and engineering
scaling. The two-value SOS state persists across all stream blocks in one run.
Configuration starts a fresh state, initialized from the first input sample
with `sosfilt_zi`; no startup frame is discarded, no calibration capture is
inserted and no per-frame mean is subtracted. There can still be an initial
transient, and the cutoff affects low-frequency magnitude and phase. Choose a
cutoff below the frequency band of interest, particularly for foundation data.

The original software-input voltage accompanies corrected frames internally.
Trigger windows and overlapping windows retain matching raw samples. Overload
rejection and acquisition-quality rail/DC statistics use this raw voltage,
so subtracting DC cannot conceal an ADC overload. Double-hit and spectral
processing use the corrected signal.

Persistence:

- Channel configuration adds `dc_removal_enabled` and `dc_removal_cutoff_hz`,
  with backward-compatible defaults for old files.
- VNA stores the current processed data and optional ASCII provenance/config
  fields. Legacy MATLAB variable structure and existing scaling stay intact.
- Record previews use corrected voltage; live Record files keep original
  software-input voltage, with filter parameters and explicit raw-data flags.
  The file does not grow an additional full recording copy.
- Acquisition replay of that raw Record applies the saved settings when
  imported into the replay session. Replay of already corrected VNA/Record
  does not filter again and does not pretend that raw DC can be recovered.
- Analysis Viewer opening a raw Record directly still shows raw data. This
  acquisition-only change does not alter the other product's analysis loader.
  For processed VNA, Analysis sees the stored corrected result.

Validation compares arbitrary block partitions with a single uninterrupted
SOS evaluation, constant DC, disabled channels, invalid cutoffs, replay reset,
trigger offsets, raw overload detection, overlap, raw Record bytes and VNA
round-trip. The Record worker is checked for corrected previews and raw storage,
including recording an already processed replay without double filtering.

A real CH1 IEPE run used the operator's 5 V/g sensor factor, 2560 samples/s,
512-sample frames and a 0.1 Hz cutoff for 20 seconds (51200 samples).
Concurrent raw/corrected voltage means were -0.02154301 / -0.00162503 V;
AC RMS values were 0.49556425 / 0.49557034 V for this input period.
Sixteen raw samples reached the positive ADC full code; these remain in the
raw record and are not described as repaired by high-pass filtering.
Raw Record replay reproduced all corrected samples within 1e-13 V. A saved
VNA retained both its correction settings and corrected time samples.
Local evidence is `tmp_dasp_live_20261111/dc_removal/acceptance.json`.

VIanalysis regression: 455 passed, one skipped, and one pre-existing failure
in `test_load_continuous_multiple_segments_keeps_manifest_order`. That fixture
uses a 100 Hz frame with a default 2560 Hz session, violating Record's existing
sample-rate check. The same failure was reproduced with all modified runtime
modules loaded read-only from committed HEAD `c5ccb6e`. Its test and recording
implementation were not modified by this feature.

Final PythonVNATest product validation passed 669 tests and 56 subtests.
VIanalysis rerun with only that independently reproduced baseline failure
deselected passed 455 tests and 26 subtests, with one skipped test.
Additional malformed optional-setting checks fall back to disabled defaults.
The enabled-filter USB Stop cases at 0, 20 and 200 ms after Start all released
normally; the largest measured request-to-release interval was 90.26 ms.
Settings also round-trip in a default VNA saved before the first acquisition.

## CH2 acceptance and continuous receive (2026-11-12)

The operator moved the 5 V/g IEPE accelerometer to CH2. Short raw capture and
backend/controller checks at 2560 samples/s used only CH2 as the enabled user
channel while retaining the device's established four-channel physical stream.
Wire lane 1 maps to `ai1`. Engineering scaling is applied once, using
9.80665 / 5 = 1.96133 (m/s^2)/V when that operator-supplied sensitivity is selected.
The DASP snapshot's separate sensor coefficient is not a new hardware calibration.
No channel mode, gain, coupling or IEPE-supply command was sent.

A 20-second run with 0.1 Hz software DC removal stored 51200 samples without
full-code samples. Raw/corrected means were 0.0041846 / 0.0003424 V.
Streaming filtering matched uninterrupted filtering within 1e-13 V.
Raw data, exact sensitivity and correction settings survived the VNA round-trip.
Local evidence: `tmp_usb_ch2_backend_20261112/report.json`.

Channel configuration now permits disabling CH1 and using CH2 as the reference
and host-trigger source for NetDAQ/replay. NI/simulated retain their existing
first-channel convention. Fixed USB hardware fields are read-only in both
channel editors. The DASP compatibility profile displays "设备当前模式", rather
than presenting its internal `dc` preservation setting as verified hardware DC
coupling; its range is marked nominal. Independently qualified fixed IEPE
profiles display IEPE, while editable TCP coupling retains its own enum.
The narrow left-side controls use "设备" and a nominal-range asterisk, with full
tooltips; the channel dialog retains the complete labels. Display labels never
enter stored configuration or backend command values.
The user can still edit channel enablement, labels and engineering sensitivity.
Hardware mode/current remain unknown in the current compatibility profile.

Two initial high-rate Record attempts failed safely after approximately
122.88 and 81.792 stored seconds with invalid signed-24-bit container values.
The audited second failure began 2048 bytes into a frame; a two-byte phase
shift explains the invalid containers, but does not establish the lost samples
or recover channel order. Invalid data is rejected, never silently resynchronized
or zero-filled. These failed recordings retain incomplete manifests.

USB receive now copies a completed native block and immediately submits the
next receive on the same context before returning the copied block to the host.
There is still only one outstanding transfer, one buffer and one owner thread.
Polling timeout and quarantine behavior are retained. Stop drains the short
pending transfer without requeueing. Release/close return codes are checked;
an unconfirmed native close retains its handle and process-local lease.
Worker error handling distinguishes actual cancellation from protocol/data
errors even if Stop arrives concurrently; close failure also marks Record
incomplete rather than reporting successful completion.

With this change, an actual CH2 recording requested 25600 samples/s and used the
device's coerced 32000 samples/s. It stored 19267584 samples over 602.112 seconds,
crossing the default ten-minute boundary into a second binary segment:
154140672 bytes total, complete manifest, no invalid wire blocks or cleanup
errors. The original four-channel physical stream remained in use. Observed
process memory remained approximately 194 MB between 168 and 368 wall seconds.
Chunked replay matched the two raw segment files byte-for-byte (SHA-256
`d94e19ad0eba4bab56254fab9a2c04577c03e761de7e8201c99da1166ecb457a`);
Analysis opened the recording lazily with one CH2 series. Stored voltage stayed
raw while previews used the enabled DC filter.
Evidence: `tmp_usb_record_boundary_20261112_prefetch/report.json` and
`readback_report.json`.

Actual acquisition-window workers also passed six short Inst/Stop cases,
three-frame averaging with 50% overlap, and three-frame software-trigger
averaging with -25%, zero and +25% Delay. Trigger location matched the requested
offset and the display started at zero seconds. CH2-only selection and 1.96133
sensitivity survived GUI save/load. A further 100 owner-thread USB start/stop
cycles all released cleanly, with a maximum measured request-to-release time
of 100.84 ms. Evidence: `tmp_usb_workflow_20261112_final2/report.json` and
`tmp_usb_cycles_ch2_20261112/report.json`.

These checks do not qualify electrical range/gain, IEPE current, CH1 behavior,
thirteen-hour stability or absolute sample continuity. Without a device sample
counter, absence of invalid containers cannot independently prove no samples
were lost. The backend remains experimental, and NI remains the startup default.

Final PythonVNATest validation after the channel-display changes passed
687 tests and 56 subtests using `scripts/test_vna_product.ps1`.
Only acquisition-owned runtime/UI modules were changed in this follow-up;
no shared storage, analysis algorithm, version or packaging changes were made.

## USB voltage/DC and IEPE selector, 2026-11-12

Updated vendor-reference evidence correlates a DASP channel-settings screenshot
with checked `!B` responses: CH1/CH2 show IEPE and return 01; CH3/CH4 show voltage
and return 00. The application's earlier read-only snapshots independently
recorded 07/01/01/01, followed by 07/01/00/00 after operator changes. An explicitly
requested CH1 write 07 -> 01 received checked !COK, then read back 01/01/00/00.
The operator reports that CH1 no longer saturates in that configuration.
These historical 07 values were parsed configuration BODY bytes, not the
seven-byte reply's length field. Their physical meaning remains unqualified.

The reviewed reference `PROTOCOL_USB.md` SHA256 is
`641a736df6403e0a80f1df7a13ba26277540d4d191167c75c60bc061bbed19f5`;
`netdaq_usb.py` is
`fd2ac1bc07835bf377e355056f722417c930528103c17f7947c594dfd5d95588`;
`device_usb2404.json` is
`d7ee39f3b6dd7c702fe300d48b98f2c4e09bb719772b67c4486e41e40ceeed45`.
The reference's 37 offline consistency checks pass. This does not upgrade its
other inferred clock tiers, absolute voltage calibration or charge semantics.

Implementation:

- `UsbConnection.channel_set` permits only 00 (voltage/DC) and 01 (IEPE), on the
  exact captured USB2404V10 descriptor and firmware 2.0. It checks the channel
  index, reported type 0, configuration length 1, stopped state, !COK and a
  separate !B readback. It does not retry ambiguous writes. Raw command access
  still cannot issue arbitrary !C. The native wire request includes the even
  padding byte, while the declared command length remains seven.
- In **File / Device connection / Create USB compatibility profile from DASP**,
  rebuilding a profile adds `mode_control="usb2404_coupling"` only to channels
  currently returning 00/01. Both mode options retain exactly the same voltage
  conversion and fixed range. Unknown bytes, including 02/03/06/07, stay in
  legacy read-only entries. Existing profile files are not silently rewritten.
- The compact channel editor, channel matrix and MC Setup show DC/IEPE and can
  edit those qualified entries. Range and unknown current stay read-only.
  Internally DC uses `dc`; IEPE uses `bias` with `iepe_enabled=True` and current
  sentinel 0. This sentinel does not mean zero excitation.
- On Start, the acquisition owner validates all stream channels before writing.
  It confirms Stop before needed mode changes, writes only enabled channels,
  verifies enabled and disabled channels, then performs InitAD/Start. A rejected
  command, wrong readback or unknown observed mode prevents acquisition.
  Mode editing is disabled during Inst/Avg/Record.
- Acquisition/VNA/Record provenance uses the selected mode and configuration
  bytes, not the profile's originally captured default. DASP nominal calibration
  remains explicitly unverified. TCP type/coupling/gain rules and NI defaults
  are unchanged; no shared storage-format changes are needed.

Hardware IEPE may settle after a switch. No startup frames are discarded, no
per-frame mean is removed, and software high-pass/DC removal remains an explicit,
independent option. The charge setting 02 is deliberately unavailable.

Validation of this follow-up:

- `scripts/test_vna_product.ps1 -Product python_vna_test -Quiet` passed
  719 tests and 56 subtests, including NI/default startup, USB mode/ack/readback
  failure cases, legacy profile behavior, disabled-channel preservation,
  channel-editor/MC Setup changes and VNA exact mode/current round-trip.
- Real owner-thread CH1 DC -> IEPE acquisition completed two 1024-sample frames
  per mode at 2560 samples/s. Each mode's VNA reloaded with the selected coupling,
  IEPE flag and unknown-current sentinel. Final independent readback was
  01/01/00/00, equal to the pre-test snapshot. Evidence is retained locally in
  `tmp_usb_coupling_20261112/report.json`; the generated compatibility profile
  and VNA samples are not shipped as calibrated product profiles.
- The offscreen MC Setup render was checked with IEPE/IEPE/DC/DC labels and
  all four rows visible. No DASP window automation was required.

This is a short functional regression, not a current/compliance-voltage
measurement, independent amplitude calibration or thirteen-hour endurance test.

## Acquisition controls and DC-removal follow-up, 2026-11-12

The UI now previews the same divisor calculation used by configure. The
frequency panel shows actual Fs and dF, and restoring a saved coerced sample
rate does not overwrite it with 2.56 times the BW selection. Unsupported BW
choices are disabled using the profile's rate limit. BW sets requested sampling
rate and analysis bandwidth; it is not a programmable USB hardware low-pass.
The hardware anti-alias state remains unknown and its button is read-only.

Record length controls host read/FFT/trigger-window sample count. InitAD
contains the clock divisor and fixed stream mask, not a finite sample-count
command. Real reads returned exactly 2048, 4096 and 8192 samples at the selected
lengths. Requested/actual sampling rates checked were 2560/2560,
5120/5333.333333, 12800/12800 and 25600/32000 Hz.

Unsupported AO settings, hardware autorange, physical-path editing, input
offset/polarity and the unimplemented MC Setup bulk-copy controls are disabled.
Qualified DC/IEPE selection and host sensor units/scales remain available.
Acquisition locks configuration controls until the worker finishes. Host
trigger mode disables overlap and excludes disabled channels as trigger sources.
NI controls are restored when switching back to that backend.

MC Setup exposes the transfer-function reference for NetDAQ/replay independently
of the channel editor and trigger source. CH1 remains the default while enabled.
Real Qt acquisition workers completed three averages for each of -25%, zero and
+25% Delay using CH2 as the trigger and transfer reference. Returned keys were
ai1->ai0, ai1->ai2 and ai1->ai3; this checks routing, not physical FRF accuracy.
The same GUI checks passed with the new 0.7 Hz software high-pass and provenance
confirmed that cutoff. Electrical channel modes remained 01/01/00/00.

New/default channel configurations use a 0.7 Hz high-pass cutoff, with enable
still explicit per channel. Models, UI and VNA fallback use a common constant.
Existing explicit 0.1 Hz or other cutoffs are retained, even when disabled.
The first-order filter remains continuous across blocks and initializes from
the first sample, without discarding frames or subtracting each frame's mean.
At 0.7 Hz an ideal DC step decays to 1% in approximately 1.05 seconds; this
does not guarantee that a finite vibration frame has zero mean.

A 20-second CH2 comparison, performed before changing the default, measured
raw mean 3.586872 mV. With 0.1 Hz filtering, the last ten seconds averaged
2.259751 microvolts, while the full run averaged 0.286697 mV because of its
initial transient. Acquisition quality reports now retain separate raw and
processed-voltage means/RMS, including the last processed frame, so residual
drift and startup behavior can be checked without changing the signal.
Continuous Record still preserves original voltage.

Local evidence is in tmp_usb_controls_20261112/report.json, gui_report.json,
gui_report_07.json and the rendered configuration dialogs. These ignored files
are not calibration assets. No version, dependency or packaging changes were
made. The shared model/storage edits only change the missing/default cutoff;
both product suites are required for this follow-up.

Product regression passed 735 tests and 58 subtests. The VIanalysis regression
passed 457 tests and 28 subtests, with one skip and one pre-existing failure:
AnalysisDataTests.test_load_continuous_multiple_segments_keeps_manifest_order
creates a default 2560 Hz recording but supplies 100 Hz frames. The same failure
was reproduced in an exported, unmodified eacfdad snapshot. The recording
sample-rate consistency guard was not weakened, and the other product's test
fixture was not edited.

## Automatic device selection and updated protocol review, 2026-11-12

File / automatic acquisition-device detection is enabled by default and its
checked state is remembered. Startup and idle polls discover NI USB-4431 and
USB2404 candidates in the background. NI enumeration remains isolated in the
existing bounded subprocess. USB discovery only enumerates VID/PID and native
node names; it does not open/claim an interface, read vendor endpoints, write
channel modes, initialize sampling, or start acquisition. The existing USB lease
also excludes passive enumeration during an owned transfer or quarantine.

The initial CLI backend remains NI. Automatic selection retains the last
hardware backend when both supported families are present, uses the available
one otherwise, and never substitutes a reference USB-6000. Other NI models remain
available through manual selection with automatic detection disabled.
TCP, simulation and replay selections remain manual. No switching occurs while
acquiring, recording, loading the startup session, closing, or editing a modal
dialog. An unconfirmed Stop blocks further automatic polling/switching.

USB acquisition reuses the remembered USB transport/index/profile. A missing
or invalid profile leaves the detected USB backend read-only with Start/Avg/
Record disabled and a configuration prompt; a broken saved profile path is
retained for repair. Presence is not a descriptor/firmware or calibration
verification: acquisition still performs those existing checks before InitAD.
No profiles are fabricated from a VID/PID match.

NI and USB channel/acquisition settings are cached separately during a running
session; USB caches are additionally keyed by profile path and device index.
Switching back restores the corresponding settings. The current test title and
notes remain current. Periodic presence updates do not reload defaults or reset
channel edits. The last hardware choice and connection profile are persisted,
while these per-backend session caches are in memory.

Device-refresh QObjects/QThreads are retained until a nonblocking wait confirms
native thread completion. The native USB integration check exposed a thread-local
storage teardown race when releasing them immediately on finished; the new
completion path waits through that interval without blocking the UI. Start is
also gated while discovery/startup loading owns configuration.

Updated external references reviewed (not runtime dependencies):

```text
PROTOCOL_USB.md    b3f09ead13b1e4082fc648ad65e6445b941c68b176f52260013d89b18f9e5571
netdaq_usb.py      bdc57f9ed4c0e182c4fc86c35a69a01d7ed714a318cd58fd6a54d35778aecf99
device_usb2404.json
                  7536ac078af9153185258c24d031056df2cbb2f7d418cf5ffd3ed0126c7d50a5
```

The reference's 180 offline protocol checks and 39 profile checks pass.
Sections 2 and 6.4 confirm firmware bytes 02/00, seven-byte digital-input
response `214507ff006c0d`, and the IEPE frontend's DC-blocking behavior.
Read-only probe reports now decode firmware 2.0 and qualified channel modes.
Known IEPE/DC modes carry hardware_ac_coupled true/false; unknown modes and
the hardware high-pass cutoff stay unknown. These facts also appear in
acquisition provenance without changing the shared storage format.

`UsbConnection.digital_inputs()` validates the seven-byte reply and returns
exactly its two raw data bytes. Explicit diagnostics can request
`NetDaqBackend.probe(include_digital_inputs=True)` on the qualified descriptor/
firmware. Neither automatic detection nor ordinary acquisition requests this
command. Pin count/bit mapping are not inferred, digital output stays disabled,
and charge/other channel values remain rejected. Source files reporting
nominal software ranges are still not independent amplitude calibration.

Hardware DC blocking and the 0.7 Hz software filter are separate. As of
2026-11-13, qualified USB2404 IEPE channels default to software high-pass;
DC channels default to off. Explicit per-channel choices take precedence.
No per-frame mean is removed and no startup frame is discarded.

### CH2 raw IEPE observation

With the operator's sensor on CH2, a 30-second capture at 2560 samples/s stored
76800 raw-voltage samples. Software DC removal, triggering and excitation were
disabled. No channel-mode write was permitted by the check. All four modes
remained 01/01/00/00 before and after capture.

Nominal-voltage results: mean +3.613334 mV, standard deviation 3.160911 mV,
minimum -21.015406 mV, maximum +20.905733 mV, zero samples at the nominal rails.
The last ten seconds averaged +3.588931 mV; one-second means ranged from
+3.462516 to +3.676760 mV. The observation is consistent with the documented
DC-blocking frontend, but is not a controlled DC step or cutoff measurement.
Residual millivolt offset is not proof that hardware isolation is absent.

Applying the continuous 0.7 Hz software filter offline to exactly those saved
samples gave a last-ten-second mean -0.233472 microvolts. This comparison
does not alter the captured raw data or automatically enable filtering in the
operator's UI. Local evidence is retained in
`tmp_usb_iepe_ch2_20261112/report.json` and `ch2_raw.npz`.
Three separate GUI startup checks selected the real USB candidate using a saved
profile, enabled capture and disabled AO, with zero vendor probe calls; evidence
is in `tmp_auto_device_20261112/report.json`. These ignored local artifacts are
not shipped calibration profiles. No shared modules, dependencies or versions
are changed by this follow-up.

Final required product regression:
`powershell -NoProfile -File scripts/test_vna_product.ps1 -Product python_vna_test -Quiet`
passed 770 tests and 58 subtests. All changed modules/tests belong to
python_vna_test under the existing suite manifest; no new Python module or test
file was added. The external reference self-checks and actual CH2 observation
are additional evidence, not substitutes for this product regression.

### Software voltage ranges

For channels with validated `usb2404_coupling` options at +/-10 V, the channel
editor and MC Setup allow smaller Full Scale values and Auto. These are host
settings for plot extent, percentage-trigger voltage and software overload
rejection. They never select ADC gain, change counts-to-volts conversion, clip
stored samples or emit additional USB configuration writes. Auto uses 10 V as
the trigger/rejection reference. Hardware mode selection is locked while
acquiring/recording. The sidebar software-range selector remains available:
edits immediately affect plot extent, while the running DAQ configuration and
trigger/rejection thresholds stay at their start values. Pending ranges are
applied to the next-run settings after the worker stops. Record headers and
raw voltages are unchanged. Unknown frontend profiles retain their previous
read-only behavior.

Acquisition provenance keeps the actual profile range in
`channel_hardware_ranges` (or `channel_nominal_ranges` for DASP declarations);
`channel_full_scales` carries the effective software rejection threshold, and
`channel_software_ranges` identifies host-controlled values. Electrical
qualification flags are unchanged. The operator's confirmation of a 10 V
maximum does not establish programmable gain steps or IEPE current.

## Software high-pass baseline memory (2026-11-13)

The acquisition owner reduces raw voltage into 100 ms block means, retaining
only the latest two seconds. At least one second of valid complete blocks is
required; their median estimates the baseline. Non-finite samples and actual
24-bit ADC saturation invalidate their block. Display/software voltage ranges
are not hardware rail limits and do not influence this estimate.

Normal Stop/close releases the USB resources but retains per-channel baseline
voltages in the backend object. A subsequent run initializes the first-order
high-pass state with `sosfilt_zi(sos) * remembered_baseline`, rather than its
first vibration sample. State remains continuous within that run. Without a
valid baseline, first-sample steady-state initialization remains the fallback.
This adds no pre-acquisition wait and skips no trigger or average frame.

Observed disconnection, transport failure, changed device/profile/electrical
mode or conversion, and an explicit reset invalidate memory. Mode changes made
externally in DASP are checked at Start too. Baselines are not persisted across
application restarts. The DC-removal dialog offers a reset applied on acceptance;
cancel leaves the previous configuration and memory intact.

`dc_removal_configured` distinguishes explicit user choices from device defaults.
The optional MATLAB-compatible JSON extension preserves this flag, including
explicitly disabled high-pass. Old files with recorded DC settings are treated
as explicit choices. NI defaults and analysis algorithms are unchanged.

Provenance records per-channel initialization and initial baseline volts.
Record still stores unmodified raw voltage; replay honors cached initialization
when processing the complete recording from its beginning. Already corrected
VNA sources are not filtered twice. Replaying a later segment independently
does not reproduce the preceding segment's filter history.

Baseline memory reduces initialization error; it cannot remove every transient
after a sensor/offset change. The 0.7 Hz filter's own low-frequency attenuation
and phase response remain present. Reset after changing sensors.

## Leading zero samples and high-pass initialization (2026-11-13)

The archived CH2 raw capture contains 126 exact-zero samples at its beginning
(49.21875 ms at 2560 Hz). Initializing high-pass with the remembered 3.586 mV
offset and then filtering that prefix reproduces approximately -0.00703 m/s^2
at 5 V/g, followed by an additional offset when normal samples arrive.

For the qualified USB2404 descriptor/firmware, with zero-count conversion 0,
the backend now identifies the leading exact-zero run across **all physical
ADC channels**, including host-disabled ones. Detection ends permanently at
the first sample with any nonzero ADC channel. Subsequent zeros are ordinary
measurements. Only this initial prefix bypasses high-pass and baseline
statistics; filter state remains uninitialized until samples after the prefix.
The original prefix, timestamps, sample count and frame indices are retained.
No native read is added, no entire frame is discarded and no per-frame mean
is subtracted. This is an observed startup pattern, not general sensor-fault
detection or a guarantee that every startup transient is removed.

`startup_zero_prefix` provenance records the policy, physical channel names,
observed count and whether detection has finished. Record updates the manifest
as the length becomes known, without rewriting raw samples. Replay uses that
final count before applying channel selection. Individual segments account for
their original sample offset; new text headers include `segment_start_sample`.
An individual DAT also uses a matching adjacent manifest when available. An
isolated first DAT can infer the prefix only if it contains all detector
channels; otherwise a replay warning requests the original manifest/directory.
Ordinary recordings without this USB policy are never scanned heuristically.

## InitAD settling before Start (2026-11-16)

Twenty short hardware diagnostics associated the startup zero run with InitAD:
at 2560 samples/s immediately starting returned 126 zero samples on all four
channels. Waiting 10/25/40/50 ms after InitAD reduced that count to 99/61/23/0.
At 1280 samples/s, 50 ms still returned 62 zeros, whereas 100 ms returned none.
Immediate captures at 6400 and 12800 samples/s returned 124 and 120 zeros.
Synchronous and asynchronous USB reads, native buffer sizes of 512/4096/8192
bytes, and a nonzero initial native-buffer pattern did not change the 2560 Hz
result. Stop/Start without repeating InitAD returned no zero prefix; this was
diagnostic only and does not qualify skipping configuration or reusing FIFOs.
The evidence supports approximately 128 output sample periods of initialization,
but does not identify an individual ADC filter, FPGA buffer or firmware stage.

The operator authorized a preparation interval, superseding the previous
immediate-Start requirement for this qualified device. For the exact USB2404
descriptor and firmware 2.0, the backend now requires
`128 / actual_sample_rate + 0.005` seconds between successful InitAD acknowledgement
and Start. Stream preparation counts toward that interval. The owner thread
waits on its cancellation event in intervals no longer than 10 ms, checking both
internal and external Stop requests. Cancellation before Start releases resources
without sending Start; it also works at low rates with multi-second preparation.
The minimum interval is not an exact UI latency guarantee: OS scheduling and
USB command execution can take additional time.

No pre-acquisition reads or sample/frame discard were added. The first recorded
sample still has index zero, the first trigger/average is retained, and Record
stores raw volts. Existing leading-zero handling remains as a fallback and for
replay of older recordings. `startup_settle` provenance describes the policy,
actual rate, minimum interval, completion and elapsed time, and is included in
measurement/Record metadata. This does not qualify electrical calibration.
NI, TCP and profiles for other firmware do not inherit the settling policy.

The actual backend, with the existing operator DASP compatibility profile and
unchanged IEPE modes, passed captures at 1280/2560/6400/12800 samples/s and repeated
2560 Hz starts: each first frame had zero leading all-channel-zero samples and
retained all requested samples. Cancelling a 25.6 Hz preparation then restarting,
three-average collection, and binary Record with complete manifest and settling
metadata also passed. All tested hardware handles were released.
