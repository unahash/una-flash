package com.unahash.flash;

import android.app.AlertDialog;
import android.app.NativeActivity;
import android.content.ContentResolver;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.OpenableColumns;
import android.text.InputType;
import android.view.WindowManager;
import android.widget.EditText;
import java.io.*;

/** NativeActivity bridge for Android-owned document URIs, file grants and IME. */
public final class MainActivity extends NativeActivity {
    // NativeActivity opens the library for ANativeActivity_onCreate. Load it
    // through this class loader as well so ART can resolve our JNI callbacks.
    static { System.loadLibrary("una_flash_ui"); }

    private static final int EXPORT = 10;
    private static final long MAX_BACKUP_EXPORT_BYTES = 4L * 1024 * 1024;
    private static final long MAX_APK_EXPORT_BYTES = 128L * 1024 * 1024;
    private static native void documentChosen(int slot, String uri, String name);
    private static native void textEntered(int field, String value);
    private static native void notice(String text);
    private String pendingExport;
    private long pendingExportLimit = MAX_BACKUP_EXPORT_BYTES;

    // Document providers may re-create the Activity while a picker is open.
    @Override public void onCreate(Bundle state) {
        if (state != null) {
            pendingExport = state.getString("export");
            pendingExportLimit = state.getLong("exportLimit", MAX_BACKUP_EXPORT_BYTES);
        }
        super.onCreate(state);
    }

    @Override public void onSaveInstanceState(Bundle state) {
        super.onSaveInstanceState(state);
        state.putString("export", pendingExport);
        state.putLong("exportLimit", pendingExportLimit);
    }

    public void keepAwake(boolean on) {
        runOnUiThread(() -> {
            if (on) getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            else getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        });
    }

    public void pickFile(int slot) {
        runOnUiThread(() -> {
            Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.setType("*/*");
            startActivityForResult(intent, slot);
        });
    }

    public void editField(int field, String title, String previous) {
        runOnUiThread(() -> {
            EditText input = new EditText(this);
            input.setSingleLine(true);
            int type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
            if (field == 1) type = InputType.TYPE_CLASS_NUMBER;
            if (field == 3 || field == 5) type = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD;
            input.setInputType(type);
            input.setText(previous);
            input.selectAll();
            AlertDialog dialog = new AlertDialog.Builder(this).setTitle(title).setView(input)
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(android.R.string.ok, (d, w) -> textEntered(field, input.getText().toString())).create();
            dialog.setOnShowListener(d -> {
                input.requestFocus();
                android.view.inputmethod.InputMethodManager ime = (android.view.inputmethod.InputMethodManager)
                    getSystemService(INPUT_METHOD_SERVICE);
                ime.showSoftInput(input, android.view.inputmethod.InputMethodManager.SHOW_IMPLICIT);
            });
            dialog.show();
        });
    }

    private static void transfer(InputStream input, OutputStream output, long limit) throws IOException {
        byte[] buffer = new byte[65536];
        long count = 0;
        for (int n; (n = input.read(buffer)) != -1;) {
            count += n;
            if (count > limit) throw new IOException("Документ превышает допустимый размер.");
            output.write(buffer, 0, n);
        }
    }

    public void copyDocument(String location, String target, long limit) throws IOException {
        try (InputStream src = getContentResolver().openInputStream(Uri.parse(location));
             FileOutputStream dst = new FileOutputStream(target)) {
            if (src == null) throw new IOException("Не удалось открыть выбранный документ.");
            transfer(src, dst, limit);
        }
    }

    public void openUrl(String url) {
        if (url == null || !url.startsWith("https://")) {
            notice("Only HTTPS URLs are supported.");
            return;
        }
        runOnUiThread(() -> {
            try {
                Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
                startActivity(intent);
            } catch (Exception e) {
                notice("Failed to open link: " + e.getMessage());
            }
        });
    }

    private void exportDocument(String path, String name, String mimeType, long maxBytes) {
        runOnUiThread(() -> {
            if (pendingExport != null) {
                new File(path).delete();
                notice("Уже открыт выбор места сохранения.");
                return;
            }
            pendingExport = path;
            pendingExportLimit = maxBytes;
            Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT).setType(mimeType)
                .addCategory(Intent.CATEGORY_OPENABLE).putExtra(Intent.EXTRA_TITLE, name);
            startActivityForResult(intent, EXPORT);
        });
    }

    public void exportFile(String path, String name) {
        exportDocument(path, name, "application/zip", MAX_BACKUP_EXPORT_BYTES);
    }

    public void exportApk(String path, String name) {
        exportDocument(path, name, "application/vnd.android.package-archive", MAX_APK_EXPORT_BYTES);
    }

    @Override protected void onActivityResult(int request, int code, Intent data) {
        super.onActivityResult(request, code, data);
        Uri uri = code == RESULT_OK && data != null ? data.getData() : null;
        if (request == EXPORT && pendingExport != null) {
            File archive = new File(pendingExport);
            long limit = pendingExportLimit;
            pendingExport = null;
            pendingExportLimit = MAX_BACKUP_EXPORT_BYTES;
            if (uri == null) { archive.delete(); return; }
            new Thread(() -> {
                try (FileInputStream in = new FileInputStream(archive);
                     OutputStream out = getContentResolver().openOutputStream(uri,"wt")) {
                    if (out == null) throw new IOException("Не удалось открыть файл назначения.");
                    transfer(in, out, limit);
                    out.flush();
                    notice("Файл сохранён.");
                } catch (Exception e) {
                    notice("Не удалось сохранить файл. " + e.getMessage());
                } finally {
                    archive.delete();
                }
            }, "una-document-export").start();
        } else if (uri != null && request >= 0 && request < 3) {
            ContentResolver resolver = getContentResolver();
            try {
                resolver.takePersistableUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
                String label = uri.getLastPathSegment();
                try (Cursor cursor = resolver.query(uri, new String[]{OpenableColumns.DISPLAY_NAME}, null, null, null)) {
                    if (cursor != null && cursor.moveToFirst()) label = cursor.getString(0);
                }
                documentChosen(request, uri.toString(), label == null ? uri.toString() : label);
            } catch (Exception e) {
                notice("Не удалось открыть документ. " + e.getMessage());
            }
        }
    }
}
