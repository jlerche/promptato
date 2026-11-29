use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

pub fn load(profile: &Path) -> Result<Vec<PathBuf>> {
    let bytes = match fs::read(profile.join("projects.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("Could not read saved projects"),
    };
    serde_json::from_slice(&bytes).context("Could not read saved projects")
}

pub fn folder(path: &Path) -> Result<PathBuf> {
    let folder = path.canonicalize().context("Could not open the project folder")?;
    ensure!(folder.is_dir(), "Choose a directory for this project");
    ensure!(folder.to_str().is_some(), "The project path must be valid UTF-8");
    Ok(folder)
}

pub fn add(profile: &Path, path: &Path) -> Result<(Vec<PathBuf>, PathBuf)> {
    let folder = folder(path)?;
    let mut projects = load(profile)?;
    if !projects.contains(&folder) {
        projects.push(folder.clone());
        save(profile, &projects)?;
    }
    Ok((projects, folder))
}

pub fn remove(profile: &Path, folder: &Path) -> Result<Vec<PathBuf>> {
    let mut projects = load(profile)?;
    projects.retain(|path| path != folder);
    save(profile, &projects)?;
    Ok(projects)
}

fn save(profile: &Path, projects: &[PathBuf]) -> Result<()> {
    // The app-server worker holds the profile lock while replacing this file.
    let temporary = profile.join("projects.json.tmp");
    let mut file = File::create(&temporary).context("Could not save projects")?;
    serde_json::to_writer(&mut file, projects).context("Could not encode projects")?;
    file.flush().context("Could not save projects")?;
    file.sync_all().context("Could not sync projects")?;
    fs::rename(temporary, profile.join("projects.json")).context("Could not replace saved projects")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::unwrap_used,
        reason = "Fixture failures should fail this existing test at the assertion site."
    )]
    fn project_aliases_are_deduplicated_and_removal_preserves_the_folder() {
        let root = std::env::temp_dir().join(format!(
            "promptato-project-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos(),
        ));
        let profile = root.join("profile");
        let project = root.join("project");
        let alias = root.join("alias");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(project.join("file.txt"), "keep me").unwrap();
        std::os::unix::fs::symlink(&project, &alias).unwrap();

        assert!(load(&profile).unwrap().is_empty());
        let (entries, folder) = add(&profile, &project).unwrap();
        assert_eq!(entries, vec![folder.clone()]);
        assert_eq!(add(&profile, &alias).unwrap(), (entries, folder.clone()));
        assert!(add(&profile, &project.join("file.txt")).is_err());
        assert!(remove(&profile, &folder).unwrap().is_empty());
        assert!(load(&profile).unwrap().is_empty());
        assert_eq!(fs::read_to_string(project.join("file.txt")).unwrap(), "keep me");

        fs::remove_dir_all(root).unwrap();
    }
}
