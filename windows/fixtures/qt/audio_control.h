#pragma once

#include "tone.h"

#include <QObject>
#include <QtQml/qqmlregistration.h>

class AudioControl : public QObject {
    Q_OBJECT
    QML_ELEMENT
    QML_SINGLETON

public:
    Q_INVOKABLE void play() { tone.play(); }

private:
    FixtureTone tone;
};
