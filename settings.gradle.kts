pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
        // NewPipeExtractor wird ueber JitPack veroeffentlicht
        maven("https://jitpack.io")
    }
}
rootProject.name = "ferrodl"
include(":app")
