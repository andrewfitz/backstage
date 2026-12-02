#pragma once

#include <QAudioDevice>
#include <QAudioSink>
#include <QBuffer>
#include <QMediaDevices>

#include <cmath>
#include <memory>

class FixtureTone {
public:
    void play()
    {
        const QAudioDevice output = QMediaDevices::defaultAudioOutput();
        QAudioFormat format;
        format.setSampleRate(48000);
        format.setChannelCount(2);
        format.setSampleFormat(QAudioFormat::Int16);
        if (output.isNull() || !output.isFormatSupported(format))
            return;

        if (sink)
            sink->reset();
        sink = std::make_unique<QAudioSink>(output, format);

        constexpr int durationMs = 200;
        constexpr double frequency = 880.0;
        constexpr double tau = 6.283185307179586;
        const int frames = format.framesForDuration(durationMs * 1000);
        QByteArray samples(format.bytesForFrames(frames), Qt::Uninitialized);
        auto* pcm = reinterpret_cast<qint16*>(samples.data());
        for (int frame = 0; frame < frames; ++frame) {
            const auto sample = static_cast<qint16>(
                4096 * std::sin(tau * frequency * frame / format.sampleRate()));
            *pcm++ = sample;
            *pcm++ = sample;
        }
        buffer.close();
        buffer.setData(samples);
        buffer.open(QIODevice::ReadOnly);
        sink->start(&buffer);
    }

private:
    QBuffer buffer;
    std::unique_ptr<QAudioSink> sink;
};
