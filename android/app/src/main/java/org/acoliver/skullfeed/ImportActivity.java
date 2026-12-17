package org.acoliver.skullfeed;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.widget.ProgressBar;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.InterruptedIOException;
import java.io.OutputStream;
import java.io.OutputStreamWriter;
import java.io.Writer;
import java.nio.charset.StandardCharsets;
import java.util.Locale;
import java.util.UUID;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

public final class ImportActivity extends Activity {
    private static final int MAX_IMPORT_BYTES = 4 * 1024 * 1024;
    private static final String BUTTON_IMPORT = "Import";
    private static final String BUTTON_CANCEL = "Cancel";

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private Uri sourceUri;
    private CharSequence sharedText;
    private ExecutorService ioExecutor;
    private AlertDialog progressDialog;
    private volatile boolean cancelled;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        String validationError = readRequest(getIntent());
        if (validationError != null) {
            showError(validationError);
            return;
        }
        showConfirmation();
    }

    @Override
    protected void onDestroy() {
        cancelled = true;
        if (ioExecutor != null) {
            ioExecutor.shutdownNow();
        }
        if (progressDialog != null && progressDialog.isShowing()) {
            progressDialog.dismiss();
        }
        super.onDestroy();
    }

    private String readRequest(Intent intent) {
        if (intent == null) {
            return "No shared content was provided.";
        }

        String action = intent.getAction();
        String mimeType = intent.getType();
        if (Intent.ACTION_VIEW.equals(action)) {
            Uri uri = intent.getData();
            if (!isContentUri(uri)) {
                return "Only shared content:// items can be imported.";
            }
            if (!hasReadGrant(intent)) {
                return "The shared item did not include read access.";
            }
            if (!isSupportedMimeType(mimeType)) {
                return "The shared item must be Markdown or text.";
            }
            sourceUri = uri;
            return null;
        }

        if (!Intent.ACTION_SEND.equals(action)) {
            return "This type of shared content is not supported.";
        }

        Uri uri = getSharedUri(intent);
        if (uri != null) {
            if (!isContentUri(uri)) {
                return "Only shared content:// items can be imported.";
            }
            if (!hasReadGrant(intent)) {
                return "The shared item did not include read access.";
            }
            if (!isSupportedMimeType(mimeType)) {
                return "The shared item must be Markdown or text.";
            }
            sourceUri = uri;
            return null;
        }

        CharSequence text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
        if (text == null || (mimeType != null && !isSupportedMimeType(mimeType))) {
            return "The shared item must be Markdown or plain text.";
        }
        sharedText = text;
        return null;
    }

    private static Uri getSharedUri(Intent intent) {
        Object stream = intent.getParcelableExtra(Intent.EXTRA_STREAM);
        if (stream instanceof Uri) {
            return (Uri) stream;
        }
        ClipData clipData = intent.getClipData();
        if (clipData != null && clipData.getItemCount() > 0) {
            return clipData.getItemAt(0).getUri();
        }
        return null;
    }

    private static boolean isContentUri(Uri uri) {
        return uri != null && "content".equalsIgnoreCase(uri.getScheme());
    }

    private static boolean hasReadGrant(Intent intent) {
        return (intent.getFlags() & Intent.FLAG_GRANT_READ_URI_PERMISSION) != 0;
    }

    private static boolean isSupportedMimeType(String mimeType) {
        if (mimeType == null) {
            return false;
        }
        int parameters = mimeType.indexOf(';');
        String normalized = (parameters < 0 ? mimeType : mimeType.substring(0, parameters))
                .trim()
                .toLowerCase(Locale.ROOT);
        return "text/plain".equals(normalized)
                || "text/markdown".equals(normalized)
                || "text/x-markdown".equals(normalized)
                || "application/markdown".equals(normalized)
                || "application/x-markdown".equals(normalized);
    }

    private void showConfirmation() {
        String message = sourceUri != null
                ? "Save the shared Markdown/text file to Skullfeed's private inbox?"
                : "Save the shared text to Skullfeed's private inbox?";
        new AlertDialog.Builder(this)
                .setTitle("Import Markdown?")
                .setMessage(message)
                .setPositiveButton(BUTTON_IMPORT, (dialog, which) -> beginImport())
                .setNegativeButton(BUTTON_CANCEL, (dialog, which) -> finish())
                .setOnCancelListener(dialog -> finish())
                .show();
    }

    private void showError(String message) {
        if (isFinishing()) {
            return;
        }
        new AlertDialog.Builder(this)
                .setTitle("Import unavailable")
                .setMessage(message)
                .setPositiveButton("OK", (dialog, which) -> finish())
                .setOnCancelListener(dialog -> finish())
                .show();
    }

    private void beginImport() {
        ProgressBar progressBar = new ProgressBar(this);
        int padding = (int) (24 * getResources().getDisplayMetrics().density);
        progressBar.setPadding(padding, padding, padding, padding);
        progressDialog = new AlertDialog.Builder(this)
                .setTitle("Importing Markdown")
                .setView(progressBar)
                .setCancelable(false)
                .create();
        progressDialog.show();

        ioExecutor = Executors.newSingleThreadExecutor();
        ioExecutor.execute(() -> {
            File importedFile = null;
            Exception failure = null;
            try {
                importedFile = saveToInbox();
            } catch (Exception exception) {
                failure = exception;
            }
            File result = importedFile;
            Exception error = failure;
            mainHandler.post(() -> finishImport(result, error));
        });
    }

    private File saveToInbox() throws IOException {
        ensureNotCancelled();
        File inboxDirectory = new File(getFilesDir(), "inbox");
        if (!inboxDirectory.isDirectory() && !inboxDirectory.mkdirs() && !inboxDirectory.isDirectory()) {
            throw new IOException("Could not create the private inbox.");
        }

        File temporaryFile = File.createTempFile("import-", ".tmp", inboxDirectory);
        boolean committed = false;
        try {
            try (FileOutputStream outputFile = new FileOutputStream(temporaryFile)) {
                if (sourceUri != null) {
                    copySharedFile(outputFile);
                } else {
                    writeSharedText(outputFile);
                }
                outputFile.getFD().sync();
            }

            ensureNotCancelled();
            File destination;
            do {
                destination = new File(inboxDirectory, "shared-" + UUID.randomUUID() + ".md");
            } while (destination.exists());
            // The temporary file is in the same directory, so this installs the complete file atomically.
            if (!temporaryFile.renameTo(destination)) {
                throw new IOException("Could not save the imported item.");
            }
            committed = true;
            return destination;
        } finally {
            if (!committed && temporaryFile.exists()) {
                temporaryFile.delete();
            }
        }
    }

    private void copySharedFile(FileOutputStream outputFile) throws IOException {
        try (InputStream input = getContentResolver().openInputStream(sourceUri)) {
            if (input == null) {
                throw new IOException("Could not read the shared item.");
            }
            byte[] buffer = new byte[8192];
            int totalBytes = 0;
            int bytesRead;
            while (true) {
                ensureNotCancelled();
                int remainingWithOverflowByte = MAX_IMPORT_BYTES - totalBytes + 1;
                int readLimit = Math.min(buffer.length, remainingWithOverflowByte);
                bytesRead = input.read(buffer, 0, readLimit);
                if (bytesRead == -1) {
                    break;
                }
                if (bytesRead > MAX_IMPORT_BYTES - totalBytes) {
                    throw new IOException("The shared item exceeds the 4 MiB limit.");
                }
                outputFile.write(buffer, 0, bytesRead);
                totalBytes += bytesRead;
            }
        }
    }

    private void writeSharedText(FileOutputStream outputFile) throws IOException {
        OutputStream boundedOutput = new BoundedOutputStream(outputFile, MAX_IMPORT_BYTES);
        Writer writer = new OutputStreamWriter(boundedOutput, StandardCharsets.UTF_8);
        try {
            int offset = 0;
            while (offset < sharedText.length()) {
                ensureNotCancelled();
                int end = Math.min(offset + 8192, sharedText.length());
                if (end < sharedText.length()
                        && Character.isHighSurrogate(sharedText.charAt(end - 1))
                        && Character.isLowSurrogate(sharedText.charAt(end))) {
                    end--;
                }
                writer.append(sharedText, offset, end);
                offset = end;
            }
            writer.flush();
        } finally {
            writer.close();
        }
    }

    private void ensureNotCancelled() throws InterruptedIOException {
        if (cancelled || Thread.currentThread().isInterrupted()) {
            throw new InterruptedIOException("Import cancelled.");
        }
    }

    private void finishImport(File importedFile, Exception failure) {
        if (isFinishing() || isDestroyed()) {
            return;
        }
        if (progressDialog != null && progressDialog.isShowing()) {
            progressDialog.dismiss();
        }
        if (failure != null || importedFile == null) {
            String message = failure instanceof IOException
                    ? failure.getMessage()
                    : "Could not read the shared item.";
            showError(message == null ? "Could not read the shared item." : message);
            return;
        }

        Intent launchIntent = new Intent(this, android.app.NativeActivity.class);
        launchIntent.addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        startActivity(launchIntent);
        finish();
    }

    private static final class BoundedOutputStream extends OutputStream {
        private final OutputStream output;
        private final int maximumBytes;
        private int writtenBytes;

        private BoundedOutputStream(OutputStream output, int maximumBytes) {
            this.output = output;
            this.maximumBytes = maximumBytes;
        }

        @Override
        public void write(int value) throws IOException {
            ensureCapacity(1);
            output.write(value);
            writtenBytes++;
        }

        @Override
        public void write(byte[] bytes, int offset, int length) throws IOException {
            ensureCapacity(length);
            output.write(bytes, offset, length);
            writtenBytes += length;
        }

        private void ensureCapacity(int additionalBytes) throws IOException {
            if (additionalBytes > maximumBytes - writtenBytes) {
                throw new IOException("The shared item exceeds the 4 MiB limit.");
            }
        }
    }
}
