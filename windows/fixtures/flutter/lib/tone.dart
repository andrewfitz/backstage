import 'dart:ffi';
import 'dart:isolate';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:ffi/ffi.dart';

bool _playing = false;

Future<void> playFixtureTone() async {
  if (_playing) return;
  _playing = true;
  try {
    await Isolate.run(_playWave);
  } finally {
    _playing = false;
  }
}

void _playWave() {
  const sampleRate = 48000;
  const durationMs = 200;
  const sampleCount = sampleRate * durationMs ~/ 1000;
  const dataBytes = sampleCount * 2;
  const waveHeaderBytes = 44;

  // PlaySound holds the buffer for the duration of a synchronous call.
  final playSound = DynamicLibrary.open('winmm.dll')
      .lookupFunction<
        Int32 Function(Pointer<Uint8>, Pointer<Void>, Uint32),
        int Function(Pointer<Uint8>, Pointer<Void>, int)
      >('PlaySoundW');
  final wave = calloc<Uint8>(waveHeaderBytes + dataBytes);
  try {
    final bytes = wave.asTypedList(waveHeaderBytes + dataBytes);
    final header = ByteData.sublistView(bytes);
    bytes.setRange(0, 4, 'RIFF'.codeUnits);
    header.setUint32(4, 36 + dataBytes, Endian.little);
    bytes.setRange(8, 16, 'WAVEfmt '.codeUnits);
    header.setUint32(16, 16, Endian.little);
    header.setUint16(20, 1, Endian.little); // PCM
    header.setUint16(22, 1, Endian.little); // Mono
    header.setUint32(24, sampleRate, Endian.little);
    header.setUint32(28, sampleRate * 2, Endian.little);
    header.setUint16(32, 2, Endian.little);
    header.setUint16(34, 16, Endian.little);
    bytes.setRange(36, 40, 'data'.codeUnits);
    header.setUint32(40, dataBytes, Endian.little);

    for (var frame = 0; frame < sampleCount; frame++) {
      final sample = (4096 * math.sin(2 * math.pi * 880 * frame / sampleRate))
          .round();
      header.setInt16(waveHeaderBytes + frame * 2, sample, Endian.little);
    }

    const sndMemory = 0x0004;
    const sndNoDefault = 0x0002;
    if (playSound(wave, nullptr, sndMemory | sndNoDefault) == 0) {
      throw StateError('Windows could not play the fixture tone.');
    }
  } finally {
    calloc.free(wave);
  }
}
