pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

ApplicationWindow {
    id: fixture
    width: 480
    height: 520
    visible: true
    title: "Backstage Qt Quick"

    property int count: 0

    menuBar: MenuBar {
        Menu {
            title: "Fixture"

            Action { text: "Open Dialog"; onTriggered: fixtureDialog.open() }
            Action { text: "Open Second Window"; onTriggered: secondWindow.show() }
            Action { text: "Play Tone"; onTriggered: AudioControl.play() }
        }
    }

    ColumnLayout {
        anchors.fill: parent
        anchors.margins: 12

        Rectangle {
            Layout.preferredWidth: 96
            Layout.preferredHeight: 48
            color: fixture.count % 2 === 0 ? "#EA34B9" : "#24C78F"
        }

        Label {
            text: "Counter: " + fixture.count
            Accessible.name: "Counter"
            Accessible.description: text
        }

        Button {
            text: "Increment"
            onClicked: fixture.count += 1
        }

        GridLayout {
            columns: 2
            Layout.fillWidth: true

            Label { text: "Text" }
            TextField {
                Layout.fillWidth: true
                Accessible.name: "Text"
            }

            Label { text: "Password" }
            TextField {
                Layout.fillWidth: true
                echoMode: TextInput.Password
                Accessible.name: "Password"
            }
        }

        ListView {
            id: items
            Layout.fillWidth: true
            Layout.fillHeight: true
            Layout.minimumHeight: 112
            clip: true
            activeFocusOnTab: true
            currentIndex: -1
            Accessible.name: "Items"
            Accessible.role: Accessible.List
            model: ["Alpha", "Beta", "Gamma"]
            delegate: ItemDelegate {
                required property int index
                required property string modelData
                width: ListView.view.width
                text: modelData
                highlighted: items.currentIndex === this.index
                Accessible.role: Accessible.ListItem
                Accessible.selected: highlighted
                onClicked: items.currentIndex = this.index
            }
        }

        Button { text: "Open Dialog"; onClicked: fixtureDialog.open() }
        Button { text: "Open Second Window"; onClicked: secondWindow.show() }
        Button { text: "Play Tone"; onClicked: AudioControl.play() }
    }

    Dialog {
        id: fixtureDialog
        title: "Fixture Dialog"
        modal: true
        anchors.centerIn: parent

        contentItem: ColumnLayout {
            Label { text: "Dialog content" }
            Button { text: "Close Dialog"; onClicked: fixtureDialog.accept() }
        }
    }

    Window {
        id: secondWindow
        transientParent: fixture
        title: "Second Window"
        width: 280
        height: 140

        ColumnLayout {
            anchors.centerIn: parent
            Label { text: "Second window content" }
            Button { text: "Close Second Window"; onClicked: secondWindow.close() }
        }
    }
}
