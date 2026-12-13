#include "../src/address_resolver.h"

#include <QTest>
#include <QUrlQuery>

class AddressResolverTests final : public QObject
{
    Q_OBJECT

private slots:
    void trimsAndPreservesHttpsUrl();
    void upgradesHostToHttps();
    void searchesPlainTerms();
    void handlesLocalhostAndIpAddresses();
    void returnsEmptyForBlankInput();
};

void AddressResolverTests::trimsAndPreservesHttpsUrl()
{
    AddressResolver resolver;
    QCOMPARE(resolver.resolve(QStringLiteral("  https://example.org/path  ")),
             QUrl(QStringLiteral("https://example.org/path")));
}

void AddressResolverTests::upgradesHostToHttps()
{
    AddressResolver resolver;
    QCOMPARE(resolver.resolve(QStringLiteral("example.org")),
             QUrl(QStringLiteral("https://example.org")));
}

void AddressResolverTests::searchesPlainTerms()
{
    AddressResolver resolver;
    const QUrl result = resolver.resolve(QStringLiteral("liquid glass browser"));
    QCOMPARE(result.host(), QStringLiteral("duckduckgo.com"));
    QCOMPARE(QUrlQuery(result).queryItemValue(QStringLiteral("q")),
             QStringLiteral("liquid glass browser"));
}

void AddressResolverTests::handlesLocalhostAndIpAddresses()
{
    AddressResolver resolver;
    QCOMPARE(resolver.resolve(QStringLiteral("localhost:8080")),
             QUrl(QStringLiteral("https://localhost:8080")));
    QCOMPARE(resolver.resolve(QStringLiteral("127.0.0.1")),
             QUrl(QStringLiteral("https://127.0.0.1")));
}

void AddressResolverTests::returnsEmptyForBlankInput()
{
    AddressResolver resolver;
    QVERIFY(resolver.resolve(QStringLiteral(" \t ")).isEmpty());
}

QTEST_GUILESS_MAIN(AddressResolverTests)

#include "address_resolver_test.moc"
