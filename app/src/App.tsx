import { useEffect, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import "./App.css";

function App() {
  const [version, setVersion] = useState<string | null>(null);
  const [versionError, setVersionError] = useState(false);

  useEffect(() => {
    let active = true;

    getVersion()
      .then((appVersion) => {
        if (active) {
          setVersion(appVersion);
        }
      })
      .catch(() => {
        if (active) {
          setVersionError(true);
        }
      });

    return () => {
      active = false;
    };
  }, []);

  const versionText = version
    ? `Version ${version}`
    : versionError
      ? "Version unavailable"
      : "";

  return (
    <main className="shell" aria-labelledby="app-title">
      <div className="content">
        <h1 id="app-title">Moota</h1>
        <p className="summary">
          Phone backup is on its way. This early build only checks that the app
          installs and opens.
        </p>
        <p className="version" aria-live="polite">
          {versionText || "\u00A0"}
        </p>
      </div>
    </main>
  );
}

export default App;
