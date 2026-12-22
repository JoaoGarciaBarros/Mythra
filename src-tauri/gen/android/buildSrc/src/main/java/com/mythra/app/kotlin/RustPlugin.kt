import com.android.build.api.dsl.ApplicationExtension
import org.gradle.api.DefaultTask
import org.gradle.api.Plugin
import org.gradle.api.Project
import org.gradle.kotlin.dsl.configure
import org.gradle.kotlin.dsl.get

const val TASK_GROUP = "rust"

open class Config {
    lateinit var rootDirRel: String
}

open class RustPlugin : Plugin<Project> {
    private lateinit var config: Config

    override fun apply(project: Project) = with(project) {
        config = extensions.create("rust", Config::class.java)

        // O APK universal deve suportar Android TV / TV Box 64 bits e 32 bits.
        // O padrão inclui as duas ABIs ARM; se o CLI passar apenas uma delas via
        // -PabiList/-ParchList/-PtargetList (ex.: --target aarch64), o par ARM
        // complementar é adicionado automaticamente abaixo.
        val defaultAbiList = listOf("arm64-v8a", "armeabi-v7a");
        val defaultArchList = listOf("arm64", "arm");
        val defaultTargetList = listOf("aarch64", "armv7");
        val flavorArchList = listOf("arm64", "arm", "x86", "x86_64");
        val flavorAbiByArch = mapOf(
            "arm64" to "arm64-v8a",
            "arm" to "armeabi-v7a",
            "x86" to "x86",
            "x86_64" to "x86_64",
        );

        val requestedAbiList = (findProperty("abiList") as? String)?.split(',')?.filter { it.isNotBlank() } ?: defaultAbiList
        val requestedArchList = (findProperty("archList") as? String)?.split(',')?.filter { it.isNotBlank() } ?: defaultArchList
        val requestedTargetList = (findProperty("targetList") as? String)?.split(',')?.filter { it.isNotBlank() } ?: defaultTargetList

        val pairCount = minOf(requestedAbiList.size, requestedArchList.size, requestedTargetList.size)
        val targetPairs = mutableListOf<Triple<String, String, String>>()
        for (index in 0 until pairCount) {
            // Triple: target Rust (usado pelo BuildTask), arch (nome da task), ABI
            targetPairs.add(Triple(requestedTargetList[index], requestedArchList[index], requestedAbiList[index]))
        }
        val hasArm64 = targetPairs.any { it.third == "arm64-v8a" }
        val hasArmv7 = targetPairs.any { it.third == "armeabi-v7a" }
        if (hasArm64 && !hasArmv7) {
            targetPairs.add(Triple("armv7", "arm", "armeabi-v7a"))
        }
        if (hasArmv7 && !hasArm64) {
            targetPairs.add(Triple("aarch64", "arm64", "arm64-v8a"))
        }

        val abiList = targetPairs.map { it.third }
        val archList = targetPairs.map { it.second }
        val targetsList = targetPairs.map { it.first }

        extensions.configure<ApplicationExtension> {
            @Suppress("UnstableApiUsage")
            flavorDimensions.add("abi")
            productFlavors {
                create("universal") {
                    dimension = "abi"
                    ndk {
                        abiFilters += abiList
                    }
                }
                flavorArchList.forEach { arch ->
                    create(arch) {
                        dimension = "abi"
                        ndk {
                            abiFilters.add(flavorAbiByArch.getValue(arch))
                        }
                    }
                }
            }
        }

        afterEvaluate {
            for (profile in listOf("debug", "release")) {
                val profileCapitalized = profile.replaceFirstChar { it.uppercase() }
                val buildTask = tasks.maybeCreate(
                    "rustBuildUniversal$profileCapitalized",
                    DefaultTask::class.java
                ).apply {
                    group = TASK_GROUP
                    description = "Build dynamic library in $profile mode for all targets"
                }

                tasks["mergeUniversal${profileCapitalized}JniLibFolders"].dependsOn(buildTask)

                for (targetPair in targetsList.withIndex()) {
                    val targetName = targetPair.value
                    val targetArch = archList[targetPair.index]
                    val targetArchCapitalized = targetArch.replaceFirstChar { it.uppercase() }
                    val targetBuildTask = project.tasks.register(
                        "rustBuild$targetArchCapitalized$profileCapitalized",
                        BuildTask::class.java
                    ) {
                        group = TASK_GROUP
                        description = "Build dynamic library in $profile mode for $targetArch"
                        rootDirRel = config.rootDirRel
                        projectDir = project.projectDir.path
                        target = targetName
                        release = profile == "release"
                    }

                    buildTask.dependsOn(targetBuildTask)
                    tasks["merge$targetArchCapitalized${profileCapitalized}JniLibFolders"].dependsOn(
                        targetBuildTask
                    )
                }
            }
        }
    }
}