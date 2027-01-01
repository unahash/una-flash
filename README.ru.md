# UNA Flash для Antminer Z15 / Z15e / Z15j

[English version](README.md)

UNA Flash — графический установщик, который записывает проверенные выпуски [UNA OS](https://github.com/unahash/una-os) (`manual-nand` ZIP) в NAND контроллеров Antminer Z15 / Z15e / Z15j / Z11 через аутентифицированный SSH (а также подготавливает загрузочные SD-карты FAT32) и прошивает [UNA Axe](https://github.com/unahash/una-axe) на майнеры Bitaxe / NerdQAxe++ (ESP32-S3) по COM / USB-C или Wi-Fi HTTP OTA. Приложение синхронизируется напрямую с OCI-индексом `https://hub.unahash.com` (`una/catalog/index:latest`: `index.json`, по запросу `asic-<family>.json`, `una-axe.json` и `unaflash.json`), проверяет криптографическую подпись Ed25519, размер и SHA-256 каждого артефакта и умеет проверять наличие собственных обновлений. SSH-клиент встроен в приложение (чистый Rust, без OpenSSL).

## Скачать и запустить

- [Релизы UNA Flash на GitHub](https://github.com/unahash/una-flash/releases)
- [Страница релизов UNAHASH](https://unahash.com/releases/)
- [OCI Hub UNAHASH (`hub.unahash.com`)](https://hub.unahash.com)

| Платформа | Первый запуск |
| --- | --- |
| Android 8 и новее, ARM64 и x86-64 | Установите APK. Телефону нужен доступ к SSH-порту ASIC или HTTP OTA-порту UNA Axe по локальной сети или VPN. |
| macOS 11 и новее (Apple Silicon & Intel) | Скачайте архив для Apple Silicon или Intel, распакуйте и откройте `UNA Flash.app`. Для сборки с подписью ad hoc macOS может потребовать разрешения: **Системные настройки → Конфиденциальность и безопасность → Открыть всё равно** (или `xattr -cr "UNA Flash.app"`). |
| Windows x64 | Распакуйте ZIP и запустите `UNA Flash.exe`. |
| Debian / Ubuntu, amd64 и arm64 | Установите пакет через `sudo apt install ./имя-пакета.deb` и откройте UNA Flash из меню приложений. |
| Linux, x86-64 и AArch64 | Распакуйте `.tar.gz` и запустите `./UNA-Flash` в графической сессии X11 или XWayland с OpenGL и `libxkbcommon-x11`. |

## Каталог unahash.com и проверка целостности

При запуске UNA Flash запрашивает только корневой индекс `index.json` из OCI-индекса `GET https://hub.unahash.com/v2/una/catalog/index/manifests/latest` (`Accept: application/vnd.oci.image.manifest.v1+json`) и по запросу загружает проверенные по размеру и SHA-256 слои:
- `index.json` — лёгкий корневой индекс (~1 КиБ) со списком семейств ASIC, каналов (`stable`/`rc`) и SHA-256 всех секций.
- `asic-<family>.json` (например, `asic-z15.json`, `asic-z11.json`) — готовые к прошивке `manual-nand` ZIP и OTA `rootfs` конкретного семейства, загружается только при выборе или обнаружении этого семейства.
- `una-axe.json` — подписанные выпуски UNA Axe (ESP32-S3: NerdQAxe++, Bitaxe Gamma, Gamma Hex), загружается при выборе UNA Axe.
- `unaflash.json` — опубликованные версии UNA Flash для проверки обновлений (`windows-x64`, `linux-x86_64`, `macos-arm64`, `macos-x86_64`, `android`).

Меры безопасности при загрузке и проверке:
- В `una-flash-core` вшит официальный публичный ключ Ed25519 каталога релизов. Корневой `index.json` и все секции (`asic-<family>.json`, `una-axe.json`, `unaflash.json`) проверяются в строгом режиме (fail-closed) по SHA-256 из `index.json` и подписанному конверту `{"signed", "signature"}`.
- Допускаются только хосты каталога `hub.unahash.com` и `unahash.com` и канонические HTTPS OCI blob-ссылки загрузки с `hub.unahash.com` (`/v2/<repo>/blobs/sha256:<digest>`).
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

### Antminer Z15 / Z15e / Z15j (SSH / SD)

1. **Источники прошивки:** выберите модель (`Antminer Z15`, `Z15e`, `Z15j`) и канал в режиме **Каталог сайта**, либо выберите локальный ZIP-архив. При необходимости нажмите **Подготовить SD-карту**, чтобы безопасно распаковать файлы загрузки на съёмную FAT32 SD-карту (защищено от выбора `$HOME`, системных папок, симлинков и непустых каталогов без подтверждения).
2. **Подключение к ASIC (SSH):** укажите адрес, порт, пароль или закрытый ключ SSH и (рекомендуется) `known_hosts`.
3. **Проверка и прошивка:** нажмите **Проверить устройство**, сверьте параметры и подтвердите установку.

При установке приложение сохраняет локальную резервную копию устаревших файлов конфигурации предыдущей прошивки (при их наличии на контроллере) в `~/.local/state/una-flash/backups`. После успешной записи NAND и обратного чтения контроллер сверяет каждый файл с копией перед удалением.

Оставьте питание включённым до завершения операции. При разрыве связи нажмите **Статус** с прежними параметрами. `verified` означает, что обратное чтение и очистка завершены.

### UNA Axe — Bitaxe / NerdQAxe++ (ESP32-S3: COM / USB-C и Wi-Fi OTA)

1. Выберите любую модель Bitaxe, NerdQAxe++ или Gamma Hex в выпадающем списке моделей в карточке **1 Прошивка**.
2. Карточка **2 Подключение** автоматически переключится на **COM / USB** (по умолчанию на ПК) или **Wi-Fi OTA (HTTP)**.
3. Скачайте проверенный выпуск из подписанной секции `una-axe.json` или выберите локальные `.bin`-файлы во вкладке **Локальный .bin** (`Полный образ (0x0 — merged)` или 3 файла `Сохранить Wi-Fi и настройки (3 файла)`).
4. Выберите COM-порт (или введите IP-адрес устройства для HTTP OTA) и нажмите **Прошить UNA Axe**.

## Внутренняя проверка архива (xtask)

```bash
cargo run -p xtask -- verify-public-release \
  --model z15e \
  --firmware /path/to/manual-NAND.zip \
  --sha256 '<64-hex-sha256>'
```

## Сборка из исходников

Требуется Rust `1.100.1` (зафиксирован в `rust-toolchain.toml`, MSRV `1.100`).

```sh
cargo build --locked --release -p una-flash-ui
cargo test --locked --workspace
```

Для встраивания ARMv7 `una-mtd-helper` (требуется для прошивки поверх чистой UNA OS по SSH):

```sh
rustup target add armv7-unknown-linux-musleabihf
cargo build --locked --release --target armv7-unknown-linux-musleabihf -p una-mtd-helper
export UNA_MTD_HELPER_BIN="$(pwd)/target/armv7-unknown-linux-musleabihf/release/una-mtd-helper"
cargo build --locked --release -p una-flash-ui
```

См. также [руководство по упаковке дистрибутивов](packaging/README.ru.md) и [сборку APK для Android](android/README.ru.md).

## Лицензия

Проект распространяется под лицензией [GNU Affero General Public License v3.0 (`AGPL-3.0-only`)](LICENSE).
