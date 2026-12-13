#include "address_resolver.h"

#include <QtWebView/QtWebView>

#include <QGuiApplication>
#include <QCoreApplication>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickStyle>
#include <QUrl>

#include <cstdlib>

int main(int argc, char *argv[])
{
    QtWebView::initialize();
    QQuickStyle::setStyle(QStringLiteral("Basic"));

    QGuiApplication application(argc, argv);
    QCoreApplication::setApplicationName(QStringLiteral("Mirage"));
    QCoreApplication::setOrganizationName(QStringLiteral("Mirage"));

    AddressResolver addressResolver;
    QQmlApplicationEngine engine;
    engine.rootContext()->setContextProperty(QStringLiteral("addressResolver"), &addressResolver);

    QObject::connect(
        &engine,
        &QQmlApplicationEngine::objectCreationFailed,
        &application,
        [] { QCoreApplication::exit(EXIT_FAILURE); },
        Qt::QueuedConnection);

    engine.loadFromModule(QStringLiteral("Mirage"), QStringLiteral("Main"));
    return application.exec();
}
