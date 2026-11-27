variable "media_recovery_versions" {
  description = "Retain object versions for disposable media recovery tests. On an already versioned bucket, disabling this suspends versioning without removing old versions."
  type        = bool
  default     = false
}

module "media" {
  source          = "../modules/media"
  name            = "matrix-g0-media-${data.aws_caller_identity.current.account_id}"
  disposable      = true
  retain_versions = var.media_recovery_versions
}

moved {
  from = aws_s3_bucket.media_probe
  to   = module.media.aws_s3_bucket.media
}

moved {
  from = aws_s3_bucket_versioning.media_probe[0]
  to   = module.media.aws_s3_bucket_versioning.media[0]
}

moved {
  from = aws_s3_bucket_public_access_block.media_probe
  to   = module.media.aws_s3_bucket_public_access_block.media
}

moved {
  from = aws_s3_bucket_lifecycle_configuration.media_probe
  to   = module.media.aws_s3_bucket_lifecycle_configuration.media
}

resource "aws_iam_role_policy" "media_probe" {
  role = aws_iam_role.web.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [{
    Effect = "Allow", Action = ["s3:PutObject", "s3:GetObject", "s3:AbortMultipartUpload"], Resource = "${module.media.bucket.arn}/probe/*"
  }] })
}
