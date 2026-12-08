//! Profile (subscription / local YAML) management commands.
//!
//! A "profile" is one Clash configuration document stored on disk under the app
//! data directory; `active` marks the one currently compiled into
//! `runtime-config.yaml`. Import, activation and deletion all belong to the
//! core, so these wrappers only carry the arguments across the IPC boundary.
//!
//! Parameter mapping (checked against `src/services/tauriApi.ts`):
//!
//! | frontend call                                    | Rust parameters        |
//! |--------------------------------------------------|------------------------|
//! | `import_profile_url({ name, url })`              | `name`, `url`          |
//! | `import_profile_yaml({ name, yamlContent })`     | `name`, `yaml_content` |
//! | `activate_profile({ id })`                       | `id`                   |
//! | `delete_profile({ id })`                         | `id`                   |
//! | `get_profile_content({ id })`                    | `id`                   |
//! | `save_profile_content({ id, content })`          | `id`, `content`        |

use tauri::State;

use crate::core::AppState;
use crate::models::ProfileItem;

/// All stored profiles, active first.
#[tauri::command]
pub async fn list_profiles(state: State<'_, AppState>) -> Result<Vec<ProfileItem>, String> {
    // Infallible in the core: an empty profile list is still a valid list.
    Ok(state.list_profiles().await)
}

/// Download a subscription URL, store it as a profile and return its metadata.
#[tauri::command]
pub async fn import_profile_url(
    state: State<'_, AppState>,
    name: String,
    url: String,
) -> Result<ProfileItem, String> {
    state.import_profile_url(name, url).await
}

/// Store a pasted / uploaded YAML document as a profile.
#[tauri::command]
pub async fn import_profile_yaml(
    state: State<'_, AppState>,
    name: String,
    yaml_content: String,
) -> Result<ProfileItem, String> {
    state.import_profile_yaml(name, yaml_content).await
}

/// Make `id` the active profile and rebuild the runtime config from it.
#[tauri::command]
pub async fn activate_profile(
    state: State<'_, AppState>,
    id: String,
) -> Result<ProfileItem, String> {
    state.activate_profile(id).await
}

/// Remove the profile (and its YAML file). Returns whether a profile was removed.
#[tauri::command]
pub async fn delete_profile(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.delete_profile(id).await
}

/// Raw YAML of a profile, for the editor view.
#[tauri::command]
pub async fn get_profile_content(state: State<'_, AppState>, id: String) -> Result<String, String> {
    state.get_profile_content(id).await
}

/// Overwrite a profile's YAML (editor save). Returns whether the write landed.
#[tauri::command]
pub async fn save_profile_content(
    state: State<'_, AppState>,
    id: String,
    content: String,
) -> Result<bool, String> {
    state.save_profile_content(id, content).await
}

/// The generated, effective runtime configuration including the injected
/// per-app `PROCESS-NAME` / `PROCESS-PATH` block and `find-process-mode`.
#[tauri::command]
pub async fn get_runtime_config_yaml(state: State<'_, AppState>) -> Result<String, String> {
    state.get_runtime_config_yaml().await
}
