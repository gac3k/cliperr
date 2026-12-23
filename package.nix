{
  lib,
  stdenv,
  rustPlatform,
  makeWrapper,
  desktopToDarwinBundle,
  libGL,
  libnotify,
  libx11,
  libxcb,
  libxcursor,
  libxi,
  libxkbcommon,
  libxrandr,
  openssh,
  wayland,
  wl-clipboard,
}:
rustPlatform.buildRustPackage {
  pname = "cliperr";
  # Cargo.toml is the one place to bump it; see "Releasing" in the README.
  version = (lib.importTOML ./Cargo.toml).package.version;

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./assets
      ./src
    ];
  };

  cargoLock.lockFile = ./Cargo.lock;

  # On macOS the hook turns the desktop entry and its icon into
  # Applications/cliperr.app, so launchers find it there as well.
  nativeBuildInputs =
    lib.optionals stdenv.hostPlatform.isLinux [ makeWrapper ]
    ++ lib.optionals stdenv.hostPlatform.isDarwin [ desktopToDarwinBundle ];

  # The launcher entry opens the settings window.
  postInstall = ''
    install -Dm644 assets/cliperr.desktop -t $out/share/applications
    install -Dm644 assets/cliperr.svg -t $out/share/icons/hicolor/scalable/apps
  '';

  # Linux only. The settings window (winit, glutin) loads these with dlopen,
  # so nothing links against them and they have to be on the rpath. The
  # clipboard and notifications go through wl-clipboard and notify-send. ssh
  # is appended rather than prepended: the system's own client, if on PATH,
  # is the one whose configuration the user maintains.
  postFixup = lib.optionalString stdenv.hostPlatform.isLinux ''
    patchelf --add-rpath ${
      lib.makeLibraryPath [
        libGL
        libx11
        libxcb
        libxcursor
        libxi
        libxkbcommon
        libxrandr
        wayland
      ]
    } $out/bin/cliperr
    wrapProgram $out/bin/cliperr \
      --prefix PATH : ${
        lib.makeBinPath [
          wl-clipboard
          libnotify
        ]
      } \
      --suffix PATH : ${lib.makeBinPath [ openssh ]}
  '';

  meta = {
    description = "Clipboard and file sync between computers over SSH, with a tray icon and a settings window";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
    mainProgram = "cliperr";
  };
}
