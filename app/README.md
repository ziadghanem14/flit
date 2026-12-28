# طيّارة ورق — التطبيق الأصلي (موبايل + كمبيوتر)

نفس كود Rust وواجهة واحدة بيطلعوا تطبيقين بـ Tauri 2:
تطبيق ويندوز للكمبيوتر، وتطبيق أندرويد للموبايل (APK حقيقي مبني بـ Rust).
الاتنين بيتكلموا نفس بروتوكول النسخة الطرفية، فأي نسخة تبعت لأي نسخة.

## بناء ويندوز

```powershell
cargo install tauri-cli --version "^2"
cd app\src-tauri
cargo tauri build
```

الناتج installer في `target\release\bundle\nsis`.

## بناء أندرويد

محتاج Android SDK + NDK وJava 17:

```bash
cargo install tauri-cli --version "^2"
cd app/src-tauri
cargo tauri android init   # أول مرة بس
cargo tauri android build --apk --debug --target aarch64
```

أو من غير ما تجهز حاجة: ارفع المشروع على GitHub وشغل workflow
`Build Tayara Waraqa apps` من تبويب Actions، هتلاقي الـ exe والـ APK
في الـ artifacts.

## ملحوظات

- الملفات اللي توصلك بتنزل في مجلد التنزيلات تحت `TayaraWaraqa`.
- على ويندوز الطيارة بتطير فوق سطح المكتب نفسه مع كل إرسال واستقبال.
- على الموبايل اختار الملفات من زرار الاختيار، وعلى الكمبيوتر تقدر تسحب
  ملفات من سطح المكتب وترميها في نافذة التطبيق.
