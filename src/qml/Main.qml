import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import QtQuick.Window
import QtQuick.Effects
import QtWebView

ApplicationWindow {
    id: root

    width: Math.min(1280, Screen.width)
    height: Math.min(820, Screen.height)
    minimumWidth: 320
    minimumHeight: 320
    visible: true
    title: {
        const page = activePage()
        return page && page.title ? page.title + " — Mirage" : "Mirage"
    }
    color: darkMode ? "#10131a" : "#e8edf4"

    property bool darkMode: true
    property int activeTabIndex: 0
    property bool compactLayout: width < 650
    property string pageAddress: "https://duckduckgo.com/"

    ListModel {
        id: tabs

        ListElement {
            label: "New Tab"
            address: "https://duckduckgo.com/"
        }
    }

    function activePage() {
        const tab = pages.itemAt(activeTabIndex)
        return tab ? tab.view : null
    }

    function navigate(input) {
        const page = activePage()
        const resolved = addressResolver.resolve(input)
        if (page && resolved.toString() !== "") {
            page.url = resolved
        }
    }

    function addTab() {
        tabs.append({ label: "New Tab", address: "https://duckduckgo.com/" })
        activeTabIndex = tabs.count - 1
        addressField.text = tabs.get(activeTabIndex).address
    }

    Item {
        id: webContent
        anchors.fill: parent

        Repeater {
            id: pages
            model: tabs

            delegate: Item {
                id: pageContainer

                required property int index
                required property string address
                property alias view: webView

                anchors.fill: parent

                WebView {
                    id: webView

                    anchors.fill: parent
                    visible: pageContainer.index === root.activeTabIndex
                    url: pageContainer.address

                    onUrlChanged: {
                        const address = url.toString()
                        tabs.setProperty(pageContainer.index, "address", address)
                        if (pageContainer.index === root.activeTabIndex) {
                            root.pageAddress = address
                            addressField.text = address
                        }
                    }

                    onTitleChanged: {
                        if (title) {
                            tabs.setProperty(pageContainer.index, "label", title)
                        }
                    }
                }
            }
        }
    }

    ShaderEffectSource {
        id: glassBackdrop

        sourceItem: root.activePage()
        sourceRect: Qt.rect(0, 0, root.width, 124)
        textureSize: Qt.size(root.width, 124)
        live: true
        visible: false
    }

    Rectangle {
        id: topGlass

        anchors.top: parent.top
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.topMargin: 16
        anchors.leftMargin: 20
        anchors.rightMargin: 20
        height: compactLayout ? 58 : 112
        radius: 25
        clip: true
        color: "transparent"
        border.width: 1
        border.color: darkMode ? "#62ffffff" : "#b9ffffff"

        MultiEffect {
            anchors.fill: parent
            source: glassBackdrop
            blurEnabled: true
            blur: 0.72
            blurMax: 32
        }

        Rectangle {
            anchors.fill: parent
            radius: parent.radius
            gradient: Gradient {
                GradientStop {
                    position: 0
                    color: darkMode ? "#d61c2431" : "#d9ffffff"
                }
                GradientStop {
                    position: 0.48
                    color: darkMode ? "#c1171d29" : "#cceff4fa"
                }
                GradientStop {
                    position: 1
                    color: darkMode ? "#b9121721" : "#c7e5eaf2"
                }
            }
            border.width: 1
            border.color: darkMode ? "#24ffffff" : "#aaffffff"
        }

        Rectangle {
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            height: 1
            radius: 1
            color: darkMode ? "#caffffff" : "#ffffffff"
            opacity: darkMode ? 0.58 : 0.92
        }

        ColumnLayout {
            anchors.fill: parent
            anchors.leftMargin: 12
            anchors.rightMargin: 12
            anchors.topMargin: 8
            anchors.bottomMargin: 8
            spacing: 6

            RowLayout {
                Layout.fillWidth: true
                Layout.preferredHeight: 34
                spacing: 6
                visible: !root.compactLayout

                Repeater {
                    model: tabs

                    delegate: Rectangle {
                        required property int index
                        required property string label

                        Layout.preferredWidth: Math.min(Math.max(tabLabel.implicitWidth + 32, 96), 210)
                        Layout.fillHeight: true
                        radius: 12
                        color: index === root.activeTabIndex
                            ? (darkMode ? "#514d5969" : "#aaffffff")
                            : (darkMode ? "#24ffffff" : "#25ffffff")
                        border.width: index === root.activeTabIndex ? 1 : 0
                        border.color: darkMode ? "#46ffffff" : "#aaffffff"

                        Text {
                            id: tabLabel
                            anchors.centerIn: parent
                            width: parent.width - 22
                            elide: Text.ElideRight
                            horizontalAlignment: Text.AlignHCenter
                            text: label || "New Tab"
                            color: darkMode ? "#f5f7fb" : "#263040"
                            font.pixelSize: 12
                        }

                        MouseArea {
                            anchors.fill: parent
                            onClicked: {
                                root.activeTabIndex = index
                                const page = root.activePage()
                                if (page) {
                                    addressField.text = page.url.toString()
                                }
                            }
                        }
                    }
                }

                Button {
                    text: "+"
                    Layout.preferredWidth: 32
                    Layout.preferredHeight: 30
                    onClicked: root.addTab()
                    background: Rectangle {
                        radius: 11
                        color: parent.down ? "#557b8798" : "#2bffffff"
                        border.width: 1
                        border.color: darkMode ? "#35ffffff" : "#99ffffff"
                    }
                    contentItem: Text {
                        text: parent.text
                        color: darkMode ? "#f5f7fb" : "#263040"
                        font.pixelSize: 20
                        horizontalAlignment: Text.AlignHCenter
                        verticalAlignment: Text.AlignVCenter
                    }
                }

                Item {
                    Layout.fillWidth: true
                }
            }

            RowLayout {
                Layout.fillWidth: true
                Layout.fillHeight: true
                spacing: 7

                Button {
                    text: "‹"
                    enabled: root.activePage() ? root.activePage().canGoBack : false
                    onClicked: root.activePage().goBack()
                    Accessible.name: "Back"
                    Layout.preferredWidth: 38
                    Layout.preferredHeight: 38
                    contentItem: Text {
                        text: "‹"
                        color: darkMode ? "#f5f7fb" : "#263040"
                        font.pixelSize: 20
                        horizontalAlignment: Text.AlignHCenter
                        verticalAlignment: Text.AlignVCenter
                    }
                    background: Rectangle {
                        radius: 14
                        color: parent.down ? "#557b8798" : (darkMode ? "#2bffffff" : "#55ffffff")
                        border.width: 1
                        border.color: darkMode ? "#42ffffff" : "#b0ffffff"
                    }
                }

                Button {
                    text: "›"
                    visible: !root.compactLayout
                    enabled: root.activePage() ? root.activePage().canGoForward : false
                    onClicked: root.activePage().goForward()
                    Accessible.name: "Forward"
                    Layout.preferredWidth: 38
                    Layout.preferredHeight: 38
                    contentItem: Text {
                        text: "›"
                        color: darkMode ? "#f5f7fb" : "#263040"
                        font.pixelSize: 20
                        horizontalAlignment: Text.AlignHCenter
                        verticalAlignment: Text.AlignVCenter
                    }
                    background: Rectangle {
                        radius: 14
                        color: parent.down ? "#557b8798" : (darkMode ? "#2bffffff" : "#55ffffff")
                        border.width: 1
                        border.color: darkMode ? "#42ffffff" : "#b0ffffff"
                    }
                }

                Button {
                    text: "↻"
                    visible: !root.compactLayout
                    onClicked: {
                        const page = root.activePage()
                        if (page) {
                            page.reload()
                        }
                    }
                    Accessible.name: "Reload"
                    Layout.preferredWidth: 38
                    Layout.preferredHeight: 38
                    contentItem: Text {
                        text: "↻"
                        color: darkMode ? "#f5f7fb" : "#263040"
                        font.pixelSize: 18
                        horizontalAlignment: Text.AlignHCenter
                        verticalAlignment: Text.AlignVCenter
                    }
                    background: Rectangle {
                        radius: 14
                        color: parent.down ? "#557b8798" : (darkMode ? "#2bffffff" : "#55ffffff")
                        border.width: 1
                        border.color: darkMode ? "#42ffffff" : "#b0ffffff"
                    }
                }

                TextField {
                    id: addressField

                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    text: root.pageAddress
                    placeholderText: "Search or enter address"
                    selectByMouse: true
                    leftPadding: 15
                    rightPadding: 15
                    color: darkMode ? "#f7f8fb" : "#202938"
                    selectionColor: darkMode ? "#5979c7" : "#8da9ed"
                    selectedTextColor: "#ffffff"
                    onAccepted: root.navigate(text)

                    background: Rectangle {
                        radius: 18
                        color: darkMode ? "#65111620" : "#aaffffff"
                        border.width: 1
                        border.color: darkMode ? "#49ffffff" : "#baffffff"
                    }
                }

                Button {
                    text: darkMode ? "Light" : "Dark"
                    visible: !root.compactLayout
                    Layout.preferredWidth: 64
                    onClicked: root.darkMode = !root.darkMode
                    Accessible.name: darkMode ? "Switch to light mode" : "Switch to dark mode"
                    contentItem: Text {
                        text: parent.text
                        color: darkMode ? "#f5f7fb" : "#263040"
                        font.pixelSize: 11
                        horizontalAlignment: Text.AlignHCenter
                        verticalAlignment: Text.AlignVCenter
                    }
                    background: Rectangle {
                        radius: 14
                        color: parent.down ? "#557b8798" : (darkMode ? "#2bffffff" : "#55ffffff")
                        border.width: 1
                        border.color: darkMode ? "#42ffffff" : "#b0ffffff"
                    }
                }
            }
        }
    }

    Rectangle {
        id: bottomTabPill

        visible: root.compactLayout
        anchors.bottom: parent.bottom
        anchors.horizontalCenter: parent.horizontalCenter
        anchors.bottomMargin: 12
        width: Math.min(parent.width - 24, 440)
        height: 58
        radius: 25
        clip: true
        color: darkMode ? "#c51c2431" : "#d9ffffff"
        border.width: 1
        border.color: darkMode ? "#65ffffff" : "#bbffffff"

        Rectangle {
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.top: parent.top
            height: 1
            color: "#ccffffff"
            opacity: 0.72
        }

        RowLayout {
            anchors.fill: parent
            anchors.leftMargin: 8
            anchors.rightMargin: 8
            spacing: 6

            Flickable {
                Layout.fillWidth: true
                Layout.fillHeight: true
                contentWidth: compactTabRow.implicitWidth
                contentHeight: height
                clip: true
                boundsBehavior: Flickable.StopAtBounds

                Row {
                    id: compactTabRow
                    height: parent.height
                    spacing: 5

                    Repeater {
                        model: tabs

                        delegate: Rectangle {
                            required property int index
                            required property string label

                            width: Math.min(Math.max(compactLabel.implicitWidth + 26, 76), 150)
                            height: 42
                            anchors.verticalCenter: parent.verticalCenter
                            radius: 17
                            color: index === root.activeTabIndex
                                ? (darkMode ? "#625d6877" : "#baffffff")
                                : (darkMode ? "#29ffffff" : "#45ffffff")

                            Text {
                                id: compactLabel
                                anchors.centerIn: parent
                                width: parent.width - 18
                                text: label || "New Tab"
                                color: darkMode ? "#f5f7fb" : "#263040"
                                font.pixelSize: 12
                                horizontalAlignment: Text.AlignHCenter
                                elide: Text.ElideRight
                            }

                            MouseArea {
                                anchors.fill: parent
                                onClicked: {
                                    root.activeTabIndex = index
                                    const page = root.activePage()
                                    if (page) {
                                        addressField.text = page.url.toString()
                                    }
                                }
                            }
                        }
                    }
                }
            }

            Button {
                text: "+"
                Layout.preferredWidth: 42
                Layout.preferredHeight: 42
                onClicked: root.addTab()
                Accessible.name: "New tab"
                contentItem: Text {
                    text: parent.text
                    color: darkMode ? "#f5f7fb" : "#263040"
                    font.pixelSize: 23
                    horizontalAlignment: Text.AlignHCenter
                    verticalAlignment: Text.AlignVCenter
                }
                background: Rectangle {
                    radius: 16
                    color: parent.down ? "#557b8798" : "#2bffffff"
                    border.width: 1
                    border.color: darkMode ? "#42ffffff" : "#b0ffffff"
                }
            }
        }
    }

}
