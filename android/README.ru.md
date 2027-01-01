# UNA Flash для Android

[English version](README.md)

APK для Android поддерживает Android 8 и новее на ARM64 и x86-64 и автоматически использует версию рабочего пространства из `crates/una-flash-ui/Cargo.toml`. Приложение подключается к ASIC по SSH (и к UNA Axe по HTTP OTA). Проверку пакета, соединение и установку выполняет общая библиотека на Rust. Android предоставляет системный выбор файлов и экранную клавиатуру.

## Прошивка

1. Установите подписанный APK и подключите телефон к сети ASIC.
2. Укажите адрес ASIC и порт SSH. Выберите закрытый ключ, файл OpenSSH `known_hosts` и ZIP manual-NAND для своего контроллера. Введите ожидаемый SHA-256 из доверенного выпуска. Для зашифрованного закрытого ключа введите его пароль.
3. Нажмите **Проверить**. Приложение покажет результат проверки устройства и пакета.
4. Нажмите **Установить…**, сверьте MAC и образ, затем нажмите **Продолжить**. Дождитесь окончания записи и проверки при включённом питании ASIC.
5. Чтобы посмотреть ход операции, используйте **Статус установки**. Снимок файлов конфигурации предыдущей прошивки можно сохранить через **Экспорт резервной копии…** и системный диалог Android.

Для стандартного порта в `known_hosts` указывается имя хоста или IP. Для другого порта используется форма `[хост]:порт`. Сверяйте ключ SSH с доверенным источником.

## Сборка подписанного APK

Нужны Rust с целями Android, JDK 17 или 21, Gradle 8.10.2, Android SDK Platform 35, Build Tools 35.0.0 и Android NDK r28c. Команды запускаются из этого каталога.

```sh
rustup target add aarch64-linux-android x86_64-linux-android armv7-unknown-linux-musleabihf
export ANDROID_HOME=/path/to/android-sdk
export ANDROID_NDK_HOME=/path/to/android-ndk-r28c
export JAVA_HOME=/path/to/jdk
export ANDROID_KEYSTORE=/private/path/una-flash-release.p12
export ANDROID_KEYSTORE_PASSWORD_FILE=/private/path/keystore.pass
./build-release.sh
```

Скрипт автоматически собирает и встраивает статический ARMv7 `una-mtd-helper` (если `UNA_MTD_HELPER_BIN` не задан заранее), собирает обе ABI с выравниванием страниц 16 КиБ, добавляет уведомления о лицензиях, проверяет выравнивание APK и подпись. Готовый файл появляется в `../dist/releases/<version>/UNA-Flash-<version>-Android.apk`. Для нестандартного расположения Gradle задайте `GRADLE`. Обновления подписываются прежним ключом с alias `una-flash` или значением `ANDROID_KEY_ALIAS`.
