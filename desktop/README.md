# Десктоп ВКонтакте Store

Окно на Tauri 2. Своего сервера нет: окно открывает сайт, вход VK ID и сессия — те же, что в браузере. Токенов VK в приложении нет.

Название продукта — «Vkontakte Store», в меню системы — «ВКонтакте Store». Идентификатор — `store.vkontakte.desktop`. Имя пакета deb — `vkontakte-store`: в поле Package кириллицу dpkg не принимает. Иконки для всех платформ лежат в `src-tauri/icons` (png, icns, ico).

Скачивание, первый запуск без подписи и выпуск релизов описаны в [корневом README](../README.md).

## Адрес сайта

Зашивается при сборке переменной `VKS_SITE_URL`. Без неё окно открывает прод `https://vkontakte.store`.

| Сборка | `VKS_SITE_URL` |
|---|---|
| прод (по умолчанию) | `https://vkontakte.store` |
| dev-стенд | `https://dev.vkontakte.store` |
| запасной хост | `https://app.vkontakte.store` |
| вёрстка на своей машине | `http://localhost:3000` или `http://127.0.0.1:3000` |

Другой адрес программа не откроет. Путь, параметры и логин в адресе тоже нельзя: окно всегда открывает корень сайта.

Локальный адрес нужен, чтобы смотреть кабинет с `bun run dev`. Войти через VK с него нельзя: VK ID принимает только https-редиректы. Вход проверяется на dev-стенде или проде.

## Навигация и вход

Кнопка «Войти» на сайте делает обычный переход на `id.vk.ru` и обратно на `/auth/vk/callback` того хоста, который открыт в окне.

В окне остаются хост сборки и его вариант с `www`, вход VK ID (`id.vk.ru`, `id.vk.com`, `login.vk.com`, `login.vk.ru`) и страница оплаты ЮKassa (`yoomoney.ru`, `yookassa.ru` и их поддомены). `http` пускается только на `localhost` и `127.0.0.1`, и только у локальной сборки. Остальные ссылки и `window.open` открываются в системном браузере. Страницы vk.com (группы, сообщество) тоже открываются снаружи, чтобы не подменять кабинет.

Cookie сессии хранит профиль окна на диске. После перезапуска человек остаётся в кабинете.

## Окно и меню

- Размер, положение, развёрнутое и полноэкранное состояние окна сохраняет `tauri-plugin-window-state`.
- `tauri-plugin-single-instance`: второй запуск возвращает фокус в открытое окно.
- Меню: «Файл» (открыть в браузере, закрыть, выход), «Правка» (штатные отмена, повтор, вырезать, копировать, вставить, выделить всё), «Вид» (обновить, на главную, во весь экран, проверить обновления), «Окно». На macOS добавлено меню приложения.
- Если при запуске до сайта не удаётся установить соединение, окно показывает встроенную страницу `ui/offline.html` с кнопкой «Повторить». Пункты «Обновить» и «На главную» на этой странице снова проверяют связь.
- `tauri-plugin-deep-link`: схема `vkstore://`. `vkstore://open/app/products?group=1` открывает `https://vkontakte.store/app/products?group=1`. На Linux обработчик прописан в `.desktop` пакетов, AppImage регистрирует его при запуске.

## Что нужно для сборки

- Rust 1.90 или новее (`rust-version` в `src-tauri/Cargo.toml`).
- Зависимости Tauri под свою ОС: <https://v2.tauri.app/start/prerequisites/>.
- На Linux: `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, `libayatana-appindicator3-dev`, `librsvg2-dev`, `patchelf`, `libssl-dev`, `libxdo-dev`, `rpm`.
- `cargo install tauri-cli --version 2.12.6 --locked`.

```bash
cd desktop/src-tauri
cargo test
cargo tauri build                                   # прод
VKS_SITE_URL=https://dev.vkontakte.store cargo tauri build   # dev-вариант
```

В конфиге включено `bundle.createUpdaterArtifacts`, поэтому для сборки пакетов нужен закрытый ключ подписи обновлений в `TAURI_SIGNING_PRIVATE_KEY` и `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Без ключа соберите без файлов обновления:

```bash
cargo tauri build --config '{"bundle":{"createUpdaterArtifacts":false}}'
```

Готовые файлы: `src-tauri/target/release/bundle/{deb,rpm,appimage,nsis,msi,dmg,macos}/`.

## Сборка в GitHub Actions

`.github/workflows/build.yml`: матрица Linux x64 (deb, AppImage, rpm), Windows x64 (NSIS, MSI), macOS Apple Silicon и macOS Intel (dmg). Запуск: пуш в `tauri` или `tauri-*`, pull request, ручной запуск (можно выбрать dev) и тег `v*`. По тегу создаётся черновик релиза с установщиками, подписями `.sig` и `latest.json`. Кэш Rust — `swatinem/rust-cache`. Ключ подписи берётся из секретов репозитория; если секрета нет, сборка идёт без файлов обновления.
