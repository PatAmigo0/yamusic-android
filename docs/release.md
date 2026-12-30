# Выпуск

Версию и `versionCode` меняют только в `android/AndroidManifest.xml`. Версия в `android/Cargo.toml` постоянная: с другой записи PGO и BOLT не подойдут.

```sh
tools/release.sh build
tools/release.sh sign               # minisign спросит пароль
tools/release.sh publish ТЕКСТ.md   # тег и выпуск на GitHub
```

Если код менялся, счёт переходов снимают заново, минут пять с телефоном на проводе. Без него `release.sh build` останавливается:

```sh
tools/apk.sh           # оставит библиотеку в target/bolt
tools/bolt.sh count    # сборка со счётчиками на телефон
tools/bolt.sh collect  # пройдёт экраны сам, музыка при нулевой громкости
```

Запись PGO (`tools/pgo.sh`) обновляют реже, после крупных правок. После неё нужен и новый счёт.

**APK подписан одним и тем же ключом, с какой бы машины его ни собрали.** Отпечаток закреплён в `tools/release.sh`, с другим ключом выпуск не соберётся. Ключ лежит в менеджере паролей, в заметке `yamusic-android.env`. На новой машине её кладут в `~/.local/share/yamusic-android/release.env` с правами 600:

```sh
rbw get --folder Dotfiles --field notes yamusic-android.env
```

Потерять этот ключ значит больше никогда не обновить приложение у тех, кто его поставил.

**minisign подтверждает, что файл выложил владелец.** Android эту подпись не читает, её проверяют руками:

```sh
minisign -Vm yamusic-android-arm64-v8a.apk -P RWRH89f/zGcWfCa3py0tmstxlOBVKazT4rMy1J3MInPC7brBn3eG4R/C
```

Выпуск 1.3.0 подписан прежним, временным ключом. Поверх него 1.4.0 не встанет, приложение надо удалить и поставить заново.
