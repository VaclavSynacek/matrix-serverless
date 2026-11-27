data "aws_caller_identity" "current" {}
resource "aws_s3_bucket" "artifacts" {
  bucket        = "matrix-g0-runtime-${data.aws_caller_identity.current.account_id}"
  force_destroy = true
}
resource "aws_s3_bucket_versioning" "artifacts" {
  bucket = aws_s3_bucket.artifacts.id
  versioning_configuration { status = "Enabled" }
}
resource "aws_s3_bucket_public_access_block" "artifacts" {
  bucket                  = aws_s3_bucket.artifacts.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}
resource "aws_s3_object" "addon" {
  bucket      = aws_s3_bucket.artifacts.id
  key         = "native/${filesha256("../../artifacts/matrix-native.zip")}.zip"
  source      = "../../artifacts/matrix-native.zip"
  source_hash = filesha256("../../artifacts/matrix-native.zip")
  depends_on  = [aws_s3_bucket_versioning.artifacts]
}
resource "aws_s3_bucket_policy" "artifacts" {
  bucket = aws_s3_bucket.artifacts.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [{
    Effect    = "Allow", Principal = { Service = "lambda.amazonaws.com" },
    Action    = ["s3:GetObject", "s3:GetObjectVersion"], Resource = "${aws_s3_bucket.artifacts.arn}/native/*",
    Condition = { StringEquals = { "aws:SourceAccount" = data.aws_caller_identity.current.account_id } }
  }] })
}
resource "aws_iam_role" "web" {
  name_prefix        = "matrix-g0-web-"
  assume_role_policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Principal = { Service = "lambda.amazonaws.com" }, Action = "sts:AssumeRole" }] })
}
resource "aws_lambdaweb_function" "probe" { function_name = "matrix-g0-native" }
resource "aws_lambdaweb_function_revision" "probe" {
  lifecycle { create_before_destroy = true }
  function_name = aws_lambdaweb_function.probe.function_name
  build_config {
    code_config {
      s3_object {
        bucket     = aws_s3_bucket.artifacts.id
        key        = aws_s3_object.addon.key
        version_id = aws_s3_object.addon.version_id
      }
    }
    runtime_config { runtime = "nodejs26.x" }
  }
  service_config {
    execution_role_arn = var.dm_test_server_name == null ? aws_iam_role.web.arn : aws_iam_role.dm_test[0].arn
    environment_variables = var.dm_test_server_name != null ? {
      MATRIX_DM_TABLE           = aws_dynamodb_table.dm_test[0].name
      MATRIX_DM_SERVER          = var.dm_test_server_name
      MATRIX_DM_ENCRYPTED       = tostring(var.dm_test_encrypted)
      MATRIX_MANAGED_USERS      = tostring(var.users != null)
      MATRIX_EXPERIMENTAL_ROOMS = tostring(var.experimental_rooms)
      MATRIX_DM_MEDIA_BUCKET    = aws_s3_bucket.media_probe.id
      } : {
      G0_MEDIA_BUCKET       = aws_s3_bucket.media_probe.id
      APPSYNC_HTTP_HOST     = aws_appsync_api.probe.dns["HTTP"]
      APPSYNC_REALTIME_HOST = aws_appsync_api.probe.dns["REALTIME"]
    }
    timeout_seconds                 = 120
    max_concurrency_per_environment = 64
  }
  depends_on = [aws_s3_bucket_policy.artifacts, aws_iam_role_policy.dm_test]
}
resource "aws_lambdaweb_function_endpoint" "probe" {
  function_name = aws_lambdaweb_function.probe.function_name
  endpoint_name = "g0"
  lifecycle {
    precondition {
      condition     = !var.use_rollback || var.rollback_artifact != null
      error_message = "Set rollback_artifact to an existing retained S3 object version before selecting rollback."
    }
  }
  endpoint_type = "HomeRegion"
  auth_type     = "IamAuth"
  revision_weight {
    revision_id = var.use_rollback ? aws_lambdaweb_function_revision.rollback[0].revision_id : aws_lambdaweb_function_revision.probe.revision_id
    weight      = 100
  }
  scaling_config { max_environments = 2 }
  throttle_config { rate_limit = 100 }
}
output "probe_domain" { value = aws_lambdaweb_function_endpoint.probe.domain_name }
