#pragma once

#include <QObject>
#include <QString>
#include <QUrl>

class AddressResolver final : public QObject
{
    Q_OBJECT

public:
    using QObject::QObject;

    Q_INVOKABLE QUrl resolve(const QString &input) const;

private:
    static QUrl searchUrl(const QString &query);
};
