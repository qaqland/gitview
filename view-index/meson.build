project(
    'view-index',
    'c',
    meson_version: '>= 1.3.0',
    version: files('../VERSION'),
    default_options: [
        'warning_level=3',
        'c_std=c23',
        'buildtype=release',
        'strip=true',
        'b_lto=true',
    ],
    license: 'GPL-2.0-only',
)

add_project_arguments(
    '-DGITVIEW_VERSION="@0@"'.format(meson.project_version()),
    language: 'c',
)

root = meson.current_source_dir()

fs = import('fs')
if not fs.exists('git/libgit.a')
    error('libgit.a not found. Run "make libgit" first.')
endif

cc = meson.get_compiler('c')

libgit = declare_dependency(
    include_directories: [
        include_directories('git'),
        include_directories('git/compat/regex'),
    ],
    compile_args: [
        '-DNO_REGEX=NeedsStartEnd',
        # Keep in sync with the Makefile
        '-DNO_OPENSSL',
        '-DNO_CURL',
        '-DNO_GETTEXT',
        '-DNO_ICONV',
        '-DSHA1_DC',
        '-DSHA256_BLK',
    ],
    dependencies: cc.find_library(
        'git',
        dirs: [root / 'git'],
        static: true,
    ),
)

deps = [
    dependency('sqlite3'),
    dependency('zlib'),
    cc.find_library('m', required: false),
    libgit,
]

exe = executable(
    'view-index',
    'view-index.c',
    dependencies: deps,
    install: true,
)

# With the VIEW_INDEX_TEST_* hooks; never install.
exe_test = executable(
    'view-index-test',
    'view-index.c',
    c_args: '-DVIEW_INDEX_TEST',
    dependencies: deps,
)
