cmake_minimum_required(VERSION 3.22)
project(BackstageQtFixtures LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
find_package(Qt6 6.12 REQUIRED COMPONENTS Widgets Quick QuickControls2 Multimedia)
qt_standard_project_setup(REQUIRES 6.12)

qt_add_executable(backstage_qt_widgets WIN32 widgets.cpp)
target_link_libraries(backstage_qt_widgets PRIVATE Qt6::Widgets Qt6::Multimedia)

qt_add_executable(backstage_qt_quick WIN32 quick.cpp)
qt_add_qml_module(backstage_qt_quick URI BackstageFixture QML_FILES Fixture.qml SOURCES audio_control.h)
target_link_libraries(backstage_qt_quick PRIVATE Qt6::Quick Qt6::QuickControls2 Qt6::Multimedia)
