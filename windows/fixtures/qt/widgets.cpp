#include "tone.h"

#include <QApplication>
#include <QDialog>
#include <QFormLayout>
#include <QFrame>
#include <QLabel>
#include <QLineEdit>
#include <QListWidget>
#include <QMainWindow>
#include <QMenuBar>
#include <QPushButton>
#include <QVBoxLayout>

int main(int argc, char* argv[])
{
    QApplication app(argc, argv);
    QMainWindow window;
    window.setWindowTitle("Backstage Qt Widgets");
    window.setAccessibleName(window.windowTitle());

    auto* body = new QWidget;
    auto* layout = new QVBoxLayout(body);
    auto* marker = new QFrame;
    marker->setFixedSize(96, 48);
    layout->addWidget(marker, 0, Qt::AlignLeft);

    auto* counter = new QLabel;
    counter->setAccessibleName("Counter");
    layout->addWidget(counter);
    auto* increment = new QPushButton("Increment");
    layout->addWidget(increment);

    int count = 0;
    const auto updateCounter = [&] {
        counter->setText(QString("Counter: %1").arg(count));
        counter->setAccessibleDescription(counter->text());

        const char* color = count % 2 == 0 ? "#EA34B9" : "#24C78F";
        marker->setStyleSheet(QString("background-color: %1;").arg(color));
    };
    updateCounter();
    QObject::connect(increment, &QPushButton::clicked, &window, [&] {
        ++count;
        updateCounter();
    });

    auto* text = new QLineEdit;
    text->setAccessibleName("Text");
    auto* password = new QLineEdit;
    password->setAccessibleName("Password");
    password->setEchoMode(QLineEdit::Password);
    auto* fields = new QFormLayout;
    fields->addRow("Text", text);
    fields->addRow("Password", password);
    layout->addLayout(fields);

    auto* items = new QListWidget;
    items->setAccessibleName("Items");
    items->addItems({"Alpha", "Beta", "Gamma"});
    layout->addWidget(items);

    QDialog dialog(&window);
    dialog.setWindowTitle("Fixture Dialog");
    dialog.setAccessibleName(dialog.windowTitle());
    dialog.setWindowModality(Qt::WindowModal);
    dialog.resize(280, 120);
    auto* dialogLayout = new QVBoxLayout(&dialog);
    dialogLayout->addWidget(new QLabel("Dialog content"));
    auto* dismiss = new QPushButton("Close Dialog");
    dialogLayout->addWidget(dismiss);
    QObject::connect(dismiss, &QPushButton::clicked, &dialog, &QDialog::accept);

    QWidget second(&window, Qt::Window);
    second.setWindowTitle("Second Window");
    second.setAccessibleName(second.windowTitle());
    second.resize(280, 140);
    auto* secondLayout = new QVBoxLayout(&second);
    secondLayout->addWidget(new QLabel("Second window content"));
    auto* closeSecond = new QPushButton("Close Second Window");
    secondLayout->addWidget(closeSecond);
    QObject::connect(closeSecond, &QPushButton::clicked, &second, &QWidget::close);

    auto* menu = window.menuBar()->addMenu("Fixture");
    FixtureTone tone;
    const auto addAction = [&](const QString& name, auto activate) {
        menu->addAction(name, &window, activate);
        auto* button = new QPushButton(name);
        layout->addWidget(button);
        QObject::connect(button, &QPushButton::clicked, &window, activate);
    };
    addAction("Open Dialog", [&] { dialog.open(); });
    addAction("Open Second Window", [&] {
        second.show();
        second.raise();
        second.activateWindow();
    });
    addAction("Play Tone", [&] { tone.play(); });

    window.setCentralWidget(body);
    window.resize(480, 520);
    window.show();
    return app.exec();
}
