package dev.misob.nova;

import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.provider.MediaStore;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.OutputStream;

/**
 * Logs → Save to file: a copy of the app log where the owner can reach it,
 * without a document picker (many Android TV boxes have none). Android 10+
 * gets Download/Nova through MediaStore, which needs no permission. Older
 * releases get the app's folder on shared storage (Android/data/…/files/logs),
 * which a file manager or a USB connection can open there. Returns the folder
 * and file name to show.
 */
public final class LogExport {
    private LogExport() {}

    public static String save(Context context, String name, byte[] bytes) throws IOException {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            String folder = Environment.DIRECTORY_DOWNLOADS + "/Nova";
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
            values.put(MediaStore.MediaColumns.MIME_TYPE, "text/plain");
            values.put(MediaStore.MediaColumns.RELATIVE_PATH, folder);
            values.put(MediaStore.MediaColumns.IS_PENDING, 1);
            ContentResolver resolver = context.getContentResolver();
            Uri uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values);
            if (uri == null) throw new IOException("Download folder unavailable");
            try (OutputStream out = resolver.openOutputStream(uri)) {
                if (out == null) throw new IOException("Download folder unavailable");
                out.write(bytes);
            } catch (IOException | RuntimeException error) {
                resolver.delete(uri, null, null);
                throw error;
            }
            values.clear();
            values.put(MediaStore.MediaColumns.IS_PENDING, 0);
            resolver.update(uri, values, null, null);
            return folder + "/" + name;
        }
        File base = context.getExternalFilesDir(null);
        if (base == null) throw new IOException("Shared storage unavailable");
        File folder = new File(base, "logs");
        if (!folder.isDirectory() && !folder.mkdirs()) {
            throw new IOException("Could not create " + folder);
        }
        File file = new File(folder, name);
        try (FileOutputStream out = new FileOutputStream(file)) {
            out.write(bytes);
            out.getFD().sync();
        }
        return file.getAbsolutePath();
    }
}
