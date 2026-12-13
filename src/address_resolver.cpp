#include "address_resolver.h"

#include <QHostAddress>
#include <QRegularExpression>
#include <QUrlQuery>

QUrl AddressResolver::resolve(const QString &input) const
{
    const QString text = input.trimmed();
    if (text.isEmpty()) {
        return {};
    }

    const QUrl explicitUrl(text);
    if (explicitUrl.scheme().compare(QStringLiteral("http"), Qt::CaseInsensitive) == 0
        || explicitUrl.scheme().compare(QStringLiteral("https"), Qt::CaseInsensitive) == 0) {
        return explicitUrl.isValid() && !explicitUrl.host().isEmpty() ? explicitUrl : QUrl{};
    }

    if (text.contains(QRegularExpression(QStringLiteral("\\s")))) {
        return searchUrl(text);
    }

    const QUrl candidate(QStringLiteral("https://") + text);
    if (!candidate.isValid() || candidate.host().isEmpty()) {
        return searchUrl(text);
    }

    QHostAddress address;
    const bool isIpAddress = address.setAddress(candidate.host());
    const bool looksLikeHost = candidate.host().contains(QLatin1Char('.'))
        || candidate.host().compare(QStringLiteral("localhost"), Qt::CaseInsensitive) == 0
        || isIpAddress;

    return looksLikeHost ? candidate : searchUrl(text);
}

QUrl AddressResolver::searchUrl(const QString &query)
{
    QUrl url(QStringLiteral("https://duckduckgo.com/"));
    QUrlQuery parameters;
    parameters.addQueryItem(QStringLiteral("q"), query);
    url.setQuery(parameters);
    return url;
}
