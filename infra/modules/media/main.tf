terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}

variable "name" {
  description = "Private bucket name for encrypted Matrix media."
  type        = string
}

variable "disposable" {
  description = "Allow bucket destruction with existing objects and expire temporary platform probes."
  type        = bool
  default     = false
}

variable "retain_versions" {
  description = "Retain object versions for media recovery."
  type        = bool
  default     = true
}

resource "aws_s3_bucket" "media" {
  bucket        = var.name
  force_destroy = var.disposable
}

resource "aws_s3_bucket_versioning" "media" {
  count  = var.retain_versions ? 1 : 0
  bucket = aws_s3_bucket.media.id
  versioning_configuration { status = "Enabled" }
}

resource "aws_s3_bucket_public_access_block" "media" {
  bucket                  = aws_s3_bucket.media.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

resource "aws_s3_bucket_lifecycle_configuration" "media" {
  bucket = aws_s3_bucket.media.id
  dynamic "rule" {
    for_each = var.disposable ? [1] : []
    content {
      id     = "abort-disposable-probes"
      status = "Enabled"
      filter { prefix = "probe/" }
      abort_incomplete_multipart_upload { days_after_initiation = 1 }
      expiration { days = 1 }
      dynamic "noncurrent_version_expiration" {
        for_each = var.retain_versions ? [1] : []
        content { noncurrent_days = 1 }
      }
    }
  }
  rule {
    id     = "abort-client-media-multipart"
    status = "Enabled"
    filter { prefix = "matrix-media/" }
    abort_incomplete_multipart_upload { days_after_initiation = 1 }
  }
}

output "bucket" {
  value = {
    name = aws_s3_bucket.media.id
    arn  = aws_s3_bucket.media.arn
  }
}
