# Test fixtures

Small binary files used by the Rust tests. They are never shipped with the app.

## `minimal.ogg`

A one-second 440 Hz sine tone, stereo, 44.1 kHz, Ogg Vorbis. It exercises the Symphonia Ogg/Vorbis decode path in the audio tests. Generated, so it carries no third-party content:

```sh
ffmpeg -f lavfi -i "sine=frequency=440:sample_rate=44100:duration=1" -ac 2 -c:a libvorbis -q:a 3 -map_metadata -1 -fflags +bitexact -flags:a +bitexact minimal.ogg
```

## `cmyk_8x4.jpg`

An 8×4 CMYK JPEG (353 bytes: SOF0 with four components and an Adobe APP14 segment), solid red (C=0, M=255, Y=255, K=0). It checks that a CMYK JPEG going to PDF is decoded and written as RGB, never embedded as `/DCTDecode` under an RGB colour space. Generated with Pillow, so it carries no third-party content:

```sh
python -c "from PIL import Image; Image.new('CMYK',(8,4),(0,255,255,0)).save('cmyk_8x4.jpg', quality=90)"
```

## `gray_alpha_bt601.avif`

A 33×25 monochrome (4:0:0) AVIF with an alpha item, 697 bytes. The gray and alpha values ramp left to right (alpha 0, 7, 14, … 224); both AV1 streams are tagged with BT.601 matrix coefficients, as libavif writes them. It checks that a gray image with alpha is not refused for a colour-matrix mismatch. Made with FFmpeg's libaom AV1 encoder from a synthetic RGBA ramp, so it carries no third-party content.
