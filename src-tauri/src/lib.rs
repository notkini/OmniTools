// Tauri commands live in the `commands/` module; processing logic in
// `processing/` is pure and unit-testable without spawning the UI.

mod commands;
mod error;
mod paths;
mod processing;
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(commands::image::StagingManager::default())
        .invoke_handler(tauri::generate_handler![
            commands::hash::hash_files,
            commands::hash::hash_cancel,
            commands::hash::compare_files,
            commands::hash::export_checksums,
            commands::image::convert_files,
            commands::image::image_cancel,
            commands::image::image_limits,
            commands::image::image_thumbnail,
            commands::image::save_converted,
            commands::image::save_all_converted,
            commands::image::discard_staged,
            commands::imageex::imageex_batch_files,
            commands::imageex::image_metadata,
            commands::imageex::imageex_crop_preview,
            commands::rename::plan_rename,
            commands::rename::apply_rename,
            commands::rename::undo_rename,
            commands::pdf::pdf_info,
            commands::pdf::pdf_batch_files,
            commands::pdf::pdf_cancel,
            commands::pdf::pdf_merge,
            commands::pdf::pdf_read_metadata,
            commands::docs::docs_engine_info,
            commands::docs::docs_batch_files,
            commands::docs::docs_cancel,
            commands::audio::audio_engine_info,
            commands::audio::audio_batch_files,
            commands::audio::audio_cancel,
            commands::audio::audio_metadata,
            commands::video::video_engine_info,
            commands::video::video_batch_files,
            commands::video::video_cancel,
            commands::video::video_metadata,
            commands::video::video_save_frames,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
