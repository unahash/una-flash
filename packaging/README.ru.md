# Дистрибутивы UNA Flash

[English version](README.md)

Исходный формат и точные версии библиотек фиксирует `Cargo.lock`. Каждая настольная сборка содержит графическое приложение и `flash-cli` для той же архитектуры. При переносе файлов оставляйте их в одном каталоге. В `.app` оба находятся в `Contents/MacOS`.

## Настольные системы

Запустите команды из корня репозитория. Подставьте значение `TARGET` из таблицы.

| Платформа | TARGET | Файлы |
|---|---|---|
| Linux x86-64 | x86_64-unknown-linux-gnu | tar.gz и deb (amd64) |
| Linux ARM64 | aarch64-unknown-linux-gnu | tar.gz и deb (arm64) |
| macOS 11+, Apple Silicon | aarch64-apple-darwin | ZIP с приложением |
| macOS 11+, Intel | x86_64-apple-darwin | ZIP с приложением |
| Windows x64 | x86_64-pc-windows-msvc или x86_64-pc-windows-gnullvm | ZIP с EXE |

```sh
rustup target add "$TARGET"
cargo build --locked --release --target "$TARGET" -p flash-cli -p una-flash-ui --bins
cargo run --locked -p xtask -- "$TARGET"
```

Для Windows в PowerShell используйте `$env:TARGET` вместо `$TARGET`. Достаточно установить стандартный компоновщик целевой системы. При кросс-сборке отдельно укажите компоновщик Cargo, C-компилятор для `ring` и SDK целевой платформы. Для заявленной совместимости Linux собирайте с glibc 2.28. Графический интерфейс Linux использует X11 или XWayland и OpenGL. Debian-пакеты содержат список системных зависимостей.

Сборки macOS требуют macOS SDK и `MACOSX_DEPLOYMENT_TARGET=11.0`. Упаковщик ставит ad hoc подпись через `codesign` на Mac либо через исполняемый файл из `RCODESIGN` при кросс-сборке. Такой архив предназначен для ручного открытия пользователем. Для распространения с доверенной подписью нужен сертификат Developer ID и отдельная нотаризация.

`xtask` кладёт в каждый дистрибутив файл лицензий зависимостей целевой сборки. Во время упаковки метаданные читаются в офлайн-режиме из подготовленного кэша Cargo. Если источники ещё не скачаны, выполните `cargo fetch --locked`.

## Android

Инструкции по сборке и подписи APK находятся в [руководстве Android](../android/README.ru.md).
