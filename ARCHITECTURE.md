# Architecture

REED QR separates QR processing from video transport and application behavior.

```mermaid
flowchart LR
    I[PNG or JPEG bytes] --> API[Python API]
    F[Application frames] --> S[Async scanner]
    L[Subscribed LiveKit video] --> A[Optional RTC adapter]
    A --> S
    S --> B[PyO3 binding]
    API --> B
    B --> C[Rust core and rxing]
    C --> R[Owned detection results]
    R --> APP[Application or agent tool]
```

Rust applications call the core directly. Text encoding follows the same public
boundary and returns a grayscale image and PNG bytes.

## Components

| Component | Responsibility |
| --- | --- |
| `crates/reed-qr-core` | Frame validation, grayscale conversion, PNG/JPEG loading, encoding, symbol location and sampling, payload text and result fidelity |
| `crates/reed-qr-python` | Private native extension, Python exceptions, buffer ownership and interpreter detachment |
| `python/reed_qr` | Typed public API, asynchronous scheduling, duplicate suppression and event delivery |
| `python/reed_qr/integrations/livekit.py` | Selected-track readers, RTC event reconciliation and source identity |

The core enables only rxing QR encoding/decoding and image PNG/JPEG support.
The core has its own binarizer and finder-pattern search, which are tested to match
rxing's results; rxing groups and samples the patterns and corrects errors.
Codec types stay private. `qrcode` and Segno are independent test encoders.

## Ownership and scheduling

The Python boundary snapshots mutable buffers before native work. Synchronous
calls detach from the interpreter but wait on the calling thread. The scanner
uses a bounded thread pool, one replaceable pending frame per source, and a
bounded result queue. Sampling and duplicate suppression are per source.

Applications own camera capture, transport connections, authorization and agent
tool registration. The RTC adapter owns its readers and scanner; it does not own
the room or change subscription policy. Track replacement assigns a new source
generation and discards late results from the previous source.

Shutdown stops admission, drops pending work, waits for active native calls, and
closes readers and workers. Native decoding is not forcibly interrupted. See the
[streaming contract](docs/streaming.md) for queue, failure and cancellation semantics.

## Decode retries

The core searches an image in passes and stops at the first one that finds a symbol,
so retries do not add symbols to a frame that already has a detection:

1. Dark modules on a light background, at full size.
2. The same with inverted luminance.
3. Half size in the original polarity. Averaging 2×2 pixels suppresses noise.
4. A sharpened copy, which separates modules that blur into each other. This pass is
   skipped for images that are blank, very noisy, or detailed without a finder pattern.
5. The sharpened copy with inverted luminance, if the second pass saw a finder pattern.

Landmarks are always in full-size coordinates.

Within a pass, a located symbol is first read as a flat one. If that fails, its module
grid is followed outwards from the finder patterns, using the boundaries between dark
and light modules. This also gives the size of a symbol whose surface is bent. The
colors are then read by a small linear filter that is fitted to the symbol's own
fixed patterns, which corrects for blur and uneven light. A symbol is dropped if its
fixed patterns do not match. A candidate that fails never fails the image.

Finder patterns that are left over in a pass are grouped again with a wider tolerance,
so a strongly tilted symbol is also found beside others.

An image follows at most 12 symbols and spends at most 10,000 modules on those that
cannot be read. One larger symbol may exceed the rest of that amount while at least a
quarter of it is left. Symbols that are read do not count towards the modules.

Version 1 symbols at levels L and M and version 2 symbols at level L are rejected if
they needed more corrections than ISO/IEC 18004 allows. Damage beyond that limit can
turn one payload into another without any other sign.

## Payloads

rxing raw result bytes contain QR codewords and are not treated as application
payload bytes. The core verifies byte-mode payloads, optionally with ECI, before
exposing complete `payload_bytes`. Mixed modes retain individual byte segments as
partial data. Structured append retains available segments without a complete payload.

Text comes from the character set that a symbol declares, decoded strictly. Kanji
mode is Shift_JIS and Hanzi mode is GB 2312 by definition. Byte-mode payloads without
ECI are read as UTF-8, or as Shift_JIS when they contain a run of at least three
full-width kana, whose bytes are invalid or rare in the other common encodings. In
mixed modes, byte segments without ECI must be ASCII or contain such a run. If any part
of a symbol cannot be read reliably, the symbol gives no text at all.

Landmarks identify detector points; the API does not infer four outer corners.
Application actions remain outside the codec and scanner.
