# UNA Flash для Antminer Z15 / Z15e / Z15j

[English version](README.md)

UNA Flash устанавливает публичные выпуски [UNA OS](https://github.com/unahash/una-os) (`manual-nand` ZIP) в NAND контроллеров Antminer Z15 / Z15e / Z15j через аутентифицированный SSH, а также подготавливает загрузочную SD-карту (FAT32). Приложение синхронизируется с каталогом `https://releases.unahash.com` (`catalog-v1.json` и `catalog-v2.json`), проверяет криптографическую подпись Ed25519, размер и SHA-256 каждого артефакта и умеет проверять наличие собственных обновлений. SSH-клиент встроен в приложение (чистый Rust, без OpenSSL).

## Скачать и запустить

- [Релизы UNA Flash на GitHub](https://github.com/unahash/una-flash/releases)
- [Публичный каталог готовых manual-NAND образов (`catalog-v1.json`)](https://releases.unahash.com/releases/catalog-v1.json)
- [Публичный модульный каталог UNA OS (`catalog-v2.json`)](https://releases.unahash.com/releases/catalog-v2.json)

| Платформа | Первый запуск |
| --- | --- |
| Android 8 и новее, ARM64 и x86-64 | Установите APK. Телефону нужен доступ к SSH-порту ASIC по локальной сети или VPN. |
| macOS 11 и новее (Apple Silicon & Intel) | Скачайте архив для Apple Silicon или Intel, распакуйте и откройте `UNA Flash.app`. Для сборки с подписью ad hoc macOS может потребовать разрешения: **Системные настройки → Конфиденциальность и безопасность → Открыть всё равно** (или `xattr -cr "UNA Flash.app"`). |
| Windows x64 | Распакуйте ZIP целиком и запустите `UNA Flash.exe`. Рядом с ним должен находиться `flash-cli.exe`. |
| Debian / Ubuntu, amd64 и arm64 | Установите пакет через `sudo apt install ./имя-пакета.deb` и откройте UNA Flash из меню приложений. CLI устанавливается как `flash-cli`. |
| Linux, x86-64 и AArch64 | Распакуйте `.tar.gz` и запустите `./UNA-Flash` в графической сессии X11 или XWayland с OpenGL и `libxkbcommon-x11`. В том же каталоге есть `./flash-cli`. |

## Каталог unahash.com и проверка целостности

При запуске UNA Flash запрашивает:
- `GET https://releases.unahash.com/releases/catalog-v1.json` — готовые к прошивке `manual-nand` ZIP-образы для Antminer Z15, Z15e и Z15j.
- `GET https://releases.unahash.com/releases/catalog-v2.json` — список моделей, ядер (`coreVersions`), прошивок (`firmwares`) и модулей (`modules`) UNA OS.
- `GET https://releases.unahash.com/unaflash.json` — опубликованные версии UNA Flash для проверки обновлений (`windows-x64`, `linux-x86_64`, `macos-arm64`, `macos-x86_64`, `android`).

Меры безопасности при загрузке и проверке:
- В `una-flash-core` вшит официальный публичный ключ Ed25519 каталога релизов. Каталоги `catalog-v1.json`, `catalog-v2.json` и `unaflash.json` проверяются в строгом режиме (fail-closed) по подписанному конверту `{"signed", "signature"}`.
- Допускаются только хосты каталога `releases.unahash.com` и `hub.unahash.com` и канонические HTTPS-ссылки загрузки с `updates.unahash.com` / `hub.unahash.com` (плюс `unahash.com` для пакетов самого UNA Flash).
- HTTP-редиректы запрещены (`max_redirects(0)`), размеры ответов ограничены (каталог ≤ 2 МиБ, прошивка ≤ 96 МиБ).
- Для локальных `manual-nand` ZIP-архивов по умолчанию требуется подписанный Ed25519-манифест (`manifest.json` + `manifest.sig`) с проверкой полных SHA-256 образов `bin/uramdisk.image.gz` и `uramdisk.image.gz`. Для собственных неподписанных тестовых сборок требуется явный флаг `--allow-unsigned-local` (или флажок-предупреждение в интерфейсе).
- Каждый скачанный файл сверяется по точному размеру и SHA-256 перед атомарным перемещением в локальный кэш (`~/.cache/una-flash` / `%LOCALAPPDATA%\una-flash\cache`).

## Подготовка устройства

| Состояние контроллера | Что требуется |
| --- | --- |
| Штатная прошивка Bitmain (Z15 / Z15e / Z15j) | SD-карта не требуется. Достаточно SSH-доступа `root`. Перед записью `mtd1` установщик автоматически останавливает `cgminer`/`bmminer`, сохраняет полный 32 МиБ бэкап `mtd1` в RAM, пишет и проверяет обратным чтением SHA-256 (с автооткатом при ошибке). |
| Загрузка с ручной карты восстановления (`una_clean_installer=1`) | Установщик проверяет хэши файлов на SD, делает бэкап (если его ещё нет) и вызывает `/opt/una/bin/una-nand install`. |
| Установленная UNA OS | Использует встроенный `una-mtd-helper` (если собран с `UNA_MTD_HELPER_BIN`) или системные утилиты MTD. Если утилиты недоступны, установщик порекомендует обновиться через веб-интерфейс UNA OS (OTA) или через SD-карту восстановления. |

## Установка через интерфейс

1. **Источники прошивки:** выберите модель (`Antminer Z15`, `Z15e`, `Z15j`) и канал в режиме **Каталог сайта**, либо выберите локальный ZIP-архив. При необходимости нажмите **Подготовить SD-карту**, чтобы безопасно распаковать файлы загрузки на съёмную FAT32 SD-карту (защищено от выбора `$HOME`, системных папок, симлинков и непустых каталогов без подтверждения).
2. **Подключение к ASIC (SSH):** укажите адрес, порт, пароль или закрытый ключ SSH и (рекомендуется) `known_hosts`.
3. **Проверка и прошивка:** нажмите **Проверить устройство**, сверьте параметры и подтвердите установку.

При установке приложение сохраняет локальную резервную копию устаревших файлов конфигурации предыдущей прошивки (при их наличии на контроллере) в `~/.local/state/una-flash/backups` (или в каталог `--backup-dir`). После успешной записи NAND и обратного чтения контроллер сверяет каждый файл с копией перед удалением.

Оставьте питание включённым до завершения операции. При разрыве связи нажмите **Статус** с прежними параметрами. `verified` означает, что обратное чтение и очистка завершены.

## Использование CLI

```bash
# Получить каталоги catalog-v1.json и catalog-v2.json и статус обновлений
flash-cli catalog --model z15e

# Проверить наличие новой версии UNA Flash для текущей платформы
flash-cli check-update

# Скачать готовый manual-nand ZIP для модели из catalog-v1.json
flash-cli download --model z15e --channel stable

# Проверить manual-nand ZIP и безопасно распаковать файлы загрузки на FAT32 SD-карту
flash-cli prepare-sd \
  --firmware /path/to/manual-NAND.zip \
  --sha256 '<64-hex-sha256>' \
  --dest /media/user/SDCARD

# Прошивка устройства по SSH
args=(--host 192.0.2.7 --port 22
      --identity-file /path/to/asic_key --known-hosts /path/to/known_hosts
      --firmware /path/to/manual-NAND.zip --sha256 '<64-hex-sha256>')
flash-cli check "${args[@]}"
flash-cli install "${args[@]}" --confirm '<confirmation из успешного check>'
flash-cli status "${args[@]}"
```

## Сборка из исходников

Требуется Rust `1.100.1` (зафиксирован в `rust-toolchain.toml`, MSRV `1.100`).

```sh
cargo build --locked --release -p flash-cli -p una-flash-ui
cargo test --locked --workspace
```

Для встраивания ARMv7 `una-mtd-helper` (требуется для прошивки поверх чистой UNA OS по SSH):

```sh
rustup target add armv7-unknown-linux-musleabihf
cargo build --locked --release --target armv7-unknown-linux-musleabihf -p una-mtd-helper
export UNA_MTD_HELPER_BIN="$(pwd)/target/armv7-unknown-linux-musleabihf/release/una-mtd-helper"
cargo build --locked --release -p flash-cli -p una-flash-ui
```

См. также [руководство по упаковке дистрибутивов](packaging/README.ru.md) и [сборку APK для Android](android/README.ru.md).

## Лицензия

Проект распространяется под лицензией [GNU Affero General Public License v3.0 (`AGPL-3.0-only`)](LICENSE).
