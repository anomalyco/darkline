plugins {
    alias(libs.plugins.reader.library)
}

dependencies {
    api(project(":engine"))
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.customview)
    testImplementation(libs.junit)
}
